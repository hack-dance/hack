/**
 * The checked-in pool table of the pooled test layout (HACK-3043).
 *
 * Which hosted pool a test file runs in is stated here, in
 * `scripts/test-pools.json`, and nowhere else. The planner looks a file up; it
 * does not read test sources for this, so no word, comment or string in a
 * source file can move a test between pools. A file changes pool only when
 * this table changes in the same diff.
 *
 * A file the table does not name runs in the Linux pool. A file whose code
 * reads the host platform, or that starts the CLI and asserts on paths, must
 * be named: `tests/test-pools.test.ts` scans the code
 * (`scripts/test-pool-scan.ts`) and fails, with the line to add or remove,
 * when the table and the code disagree.
 *
 * This module has no dependency beyond the CLI error type, so the planner can
 * load it anywhere it runs.
 */
import { resolve } from "node:path";
import { ClosedCliError } from "../src/lib/cli-result.ts";
import { isRecord } from "../src/lib/guards.ts";

/** Repository-relative path of the checked-in pool table. */
export const TEST_POOL_TABLE_PATH = "scripts/test-pools.json";

/** Schema tag of the pool table. */
export const TEST_POOL_TABLE_SCHEMA = "hack.test-pools.v1";

/** The parts of the table, in file order. */
export const TEST_POOL_TABLE_PARTS = [
  "macos_platform",
  "macos_cli_paths",
  "macos_stated",
  "linux_stated",
  "macos_unreviewed",
  "linux_unreviewed",
] as const;

export type TestPoolTablePart = (typeof TEST_POOL_TABLE_PARTS)[number];

export type TestPoolTable = {
  /**
   * macOS pool: files whose code reads the host platform, in the file itself
   * or in a test helper function it imports. A record of the code scan and
   * nothing else; the check keeps the two equal.
   */
  readonly macos_platform: readonly string[];
  /**
   * macOS pool: files that start the CLI and assert on a path, a link or a
   * file mode, and do not read the platform. Also a record of the code scan.
   */
  readonly macos_cli_paths: readonly string[];
  /**
   * macOS pool: files that need macOS for a reason the scan cannot see (a
   * volume that ignores case, a product branch only a Mac takes), each with
   * the reason.
   */
  readonly macos_stated: Readonly<Record<string, string>>;
  /**
   * Linux pool: files the scan would keep on macOS that run on Linux all the
   * same, each with the reason.
   */
  readonly linux_stated: Readonly<Record<string, string>>;
  /**
   * macOS pool: files the retired word rule kept on macOS (a platform word
   * somewhere in their text) that nobody has checked since. Removing an
   * entry sends the file to the Linux pool. Entries are not added here.
   */
  readonly macos_unreviewed: readonly string[];
  /**
   * Linux pool: files the scan would keep on macOS that ran on Linux only
   * before this table existed, and that nobody has checked since. Removing
   * an entry makes the check ask for the file in a macOS part. Entries are
   * not added here; a new file gets a reason in `linux_stated`.
   */
  readonly linux_unreviewed: readonly string[];
};

/** A table that names no file: every test file runs in the Linux pool. */
export const EMPTY_TEST_POOL_TABLE: TestPoolTable = {
  macos_platform: [],
  macos_cli_paths: [],
  macos_stated: {},
  linux_stated: {},
  macos_unreviewed: [],
  linux_unreviewed: [],
};

function refuse(detail: string): never {
  throw new ClosedCliError(`test shard: ${TEST_POOL_TABLE_PATH} ${detail}`);
}

function parsePathList(value: unknown, part: TestPoolTablePart): string[] {
  if (
    !(
      Array.isArray(value) &&
      value.every((entry) => typeof entry === "string" && entry.length > 0)
    )
  ) {
    refuse(`"${part}" must be a list of file paths.`);
  }
  return value as string[];
}

function parseReasons(
  value: unknown,
  part: TestPoolTablePart
): Record<string, string> {
  if (
    !(
      isRecord(value) &&
      Object.entries(value).every(
        ([path, reason]) =>
          path.length > 0 &&
          typeof reason === "string" &&
          reason.trim().length > 0
      )
    )
  ) {
    refuse(`"${part}" must map file paths to a reason.`);
  }
  return value as Record<string, string>;
}

/** The paths one part names. */
export function testPoolTablePaths(opts: {
  readonly table: TestPoolTable;
  readonly part: TestPoolTablePart;
}): readonly string[] {
  switch (opts.part) {
    case "macos_platform":
    case "macos_cli_paths":
    case "macos_unreviewed":
    case "linux_unreviewed":
      return opts.table[opts.part];
    default:
      return Object.keys(opts.table[opts.part]);
  }
}

/** Parse the pool table, refused closed. A path may be in one part only. */
export function parseTestPoolTable(text: string): TestPoolTable {
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    refuse("is not JSON.");
  }
  if (!isRecord(parsed) || parsed.schema !== TEST_POOL_TABLE_SCHEMA) {
    refuse(`must carry the schema ${TEST_POOL_TABLE_SCHEMA}.`);
  }
  const table: TestPoolTable = {
    macos_platform: parsePathList(parsed.macos_platform, "macos_platform"),
    macos_cli_paths: parsePathList(parsed.macos_cli_paths, "macos_cli_paths"),
    macos_stated: parseReasons(parsed.macos_stated, "macos_stated"),
    linux_stated: parseReasons(parsed.linux_stated, "linux_stated"),
    macos_unreviewed: parsePathList(
      parsed.macos_unreviewed,
      "macos_unreviewed"
    ),
    linux_unreviewed: parsePathList(
      parsed.linux_unreviewed,
      "linux_unreviewed"
    ),
  };
  const seen = new Set<string>();
  for (const part of TEST_POOL_TABLE_PARTS) {
    for (const path of testPoolTablePaths({ table, part })) {
      if (seen.has(path)) {
        refuse(`names ${path} more than once.`);
      }
      seen.add(path);
    }
  }
  return table;
}

function sortedReasons(
  reasons: Readonly<Record<string, string>>
): Record<string, string> {
  return Object.fromEntries(
    Object.entries(reasons).sort(([a], [b]) => (a < b ? -1 : 1))
  );
}

/** The table as checked in: parts in file order, paths sorted, one a line. */
export function formatTestPoolTable(table: TestPoolTable): string {
  return `${JSON.stringify(
    {
      schema: TEST_POOL_TABLE_SCHEMA,
      macos_platform: [...table.macos_platform].sort(),
      macos_cli_paths: [...table.macos_cli_paths].sort(),
      macos_stated: sortedReasons(table.macos_stated),
      linux_stated: sortedReasons(table.linux_stated),
      macos_unreviewed: [...table.macos_unreviewed].sort(),
      linux_unreviewed: [...table.linux_unreviewed].sort(),
    },
    null,
    2
  )}\n`;
}

/** The files the table keeps in the macOS pool. */
export function macosPoolTableFiles(table: TestPoolTable): Set<string> {
  return new Set([
    ...table.macos_platform,
    ...table.macos_cli_paths,
    ...Object.keys(table.macos_stated),
    ...table.macos_unreviewed,
  ]);
}

/**
 * Read the pool table of the tree at `repoRoot`, or of a source snapshot. A
 * snapshot without the table is refused: the caller decides which table a
 * tree from before the table existed is read with.
 */
export async function readTestPoolTable(opts: {
  readonly repoRoot: string;
  readonly sources?: Readonly<Record<string, string>>;
}): Promise<TestPoolTable> {
  if (opts.sources) {
    const text = opts.sources[TEST_POOL_TABLE_PATH];
    if (text === undefined) {
      throw new ClosedCliError("test shard: source snapshot is incomplete.");
    }
    return parseTestPoolTable(text);
  }
  const file = Bun.file(resolve(opts.repoRoot, TEST_POOL_TABLE_PATH));
  if (!(await file.exists())) {
    refuse("is missing.");
  }
  return parseTestPoolTable(await file.text());
}
