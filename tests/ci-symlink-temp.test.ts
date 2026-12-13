import { expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const repository = resolve(import.meta.dir, "..");
const listPath = "scripts/test-shard-symlink-temp-files.json";

function isolatedShardEnv() {
  return Object.fromEntries(
    Object.entries(process.env).filter(
      ([name]) => !name.startsWith("HACK_TEST_")
    )
  );
}

test("the fixed list names existing tracked tests and runs exactly those files", async () => {
  const selection = await Bun.file(resolve(repository, listPath)).text();
  const files: unknown = JSON.parse(selection);
  if (!Array.isArray(files) || files.length === 0) {
    throw new Error("The symlinked TMPDIR test list must be a nonempty array");
  }
  const result = Bun.spawnSync(
    [
      process.execPath,
      "scripts/test-shard.ts",
      "plan",
      "--shard=1/1",
      "--layout=full",
    ],
    {
      cwd: repository,
      env: { ...isolatedShardEnv(), HACK_TEST_SELECTION: selection },
      timeout: 5000,
    }
  );
  expect(result.exitCode, result.stderr.toString()).toBe(0);
  expect(result.stdout.toString().trim().split("\n").sort()).toEqual(files);
});

test.skipIf(process.platform !== "linux")(
  "every Linux file is assigned once across routed shards and the fixed step",
  async () => {
    const fixed = await Bun.file(resolve(repository, listPath)).text();
    const plan = (args: string[], selection?: string) => {
      const result = Bun.spawnSync(
        [process.execPath, "scripts/test-shard.ts", "plan", ...args],
        {
          cwd: repository,
          env: { ...isolatedShardEnv(), HACK_TEST_SELECTION: selection },
          timeout: 5000,
        }
      );
      expect(result.exitCode, result.stderr.toString()).toBe(0);
      return result.stdout.toString().trim().split("\n").filter(Boolean);
    };

    const expected = new Set(plan(["--shard=1/1", "--layout=full"], fixed));
    const actual: string[] = [];
    for (const shard of [5, 6, 7, 8]) {
      const args = [`--shard=${shard}/8`, "--layout=pooled"];
      const normal = plan(args);
      for (const file of normal) {
        expected.add(file);
      }
      actual.push(...plan([...args, "--route-symlink-temp=true"]));
      actual.push(...plan([`--shard=${shard - 4}/4`, "--layout=full"], fixed));
    }
    expect(actual).toContain("tests/ci-symlink-temp.test.ts");
    expect(actual.sort()).toEqual([...expected].sort());
  },
  20_000
);

test("the Linux variant runs the fixed list behind a real temp symlink and cleans up", async () => {
  const workflow = Bun.YAML.parse(
    await Bun.file(
      resolve(import.meta.dir, "../.github/workflows/ci.yml")
    ).text()
  ) as {
    jobs: Record<
      string,
      {
        steps: {
          name?: string;
          if?: string;
          run?: string;
          env?: Record<string, string>;
        }[];
      }
    >;
  };
  const steps = workflow.jobs["test-shard"]?.steps;
  const normal = steps?.find((entry) => entry.name === "Tests (shard)");
  expect(normal?.env?.HACK_TEST_SELECTION).toBe(
    "${{ needs.changes.outputs.test_files }}"
  );
  expect(normal?.run).not.toContain("TMPDIR");
  expect(normal?.run).toContain(
    "runner.os == 'Linux' && contains(fromJSON(needs.changes.outputs.test_shards), 8) && '--route-symlink-temp=true'"
  );
  const step = steps?.find(
    (entry) => entry.name === "Tests (symlinked TMPDIR)"
  );
  expect(step?.if).toBe(
    "runner.os == 'Linux' && matrix.shard > 4 && contains(fromJSON(needs.changes.outputs.test_shards), 8)"
  );
  expect(step?.env).toEqual({
    SCHEDULED_SHARDS: "${{ needs.changes.outputs.test_shards }}",
    SHARD_ID: "${{ matrix.shard }}",
  });
  if (!step?.run) {
    throw new Error("Missing symlink temp variant");
  }
  const root = await mkdtemp(join(tmpdir(), "ci-symlink-test-"));
  try {
    const bin = join(root, "bin");
    const runner = join(root, "runner");
    await mkdir(bin);
    await mkdir(runner);
    await writeFile(
      join(bin, "bun"),
      `#!${process.execPath}
import { lstatSync, realpathSync } from "node:fs";
if (!lstatSync(process.env.TMPDIR).isSymbolicLink()) process.exit(2);
if (Object.keys(process.env).some(name => name.startsWith("HACK_TEST_") && name !== "HACK_TEST_SELECTION")) process.exit(4);
if (realpathSync(process.env.TMPDIR) === process.env.TMPDIR) process.exit(3);
console.log(JSON.stringify({ args: process.argv.slice(2), selection: process.env.HACK_TEST_SELECTION }));
process.exit(Number(process.env.STUB_EXIT));
`
    );
    await chmod(join(bin, "bun"), 0o700);
    const script = step.run;
    function run(scheduled: number[], id: number, exit = 0) {
      return Bun.spawnSync(["bash", "-e", "-u", "-c", script], {
        cwd: repository,
        env: {
          ...isolatedShardEnv(),
          PATH: `${bin}:${process.env.PATH}`,
          RUNNER_TEMP: runner,
          SCHEDULED_SHARDS: JSON.stringify(scheduled),
          SHARD_ID: String(id),
          STUB_EXIT: String(exit),
          TMPDIR: runner,
        },
        stdout: "pipe",
        stderr: "pipe",
        timeout: 5000,
      });
    }
    const selection = (
      await Bun.file(resolve(repository, listPath)).text()
    ).trimEnd();
    for (const scheduled of [
      [1, 2, 3, 4, 5, 6, 7, 8],
      [5, 6, 7, 8],
      [8, 6],
      [8],
    ]) {
      const linux = scheduled.filter((id) => id > 4).sort((a, b) => a - b);
      for (const [index, id] of linux.entries()) {
        const result = run(scheduled, id);
        expect(result.exitCode, result.stderr.toString()).toBe(0);
        expect(JSON.parse(result.stdout.toString())).toEqual({
          args: [
            "scripts/test-shard.ts",
            "run",
            `--shard=${index + 1}/${linux.length}`,
            "--layout=full",
            `--durations-out=${runner}/test-shard-symlink-durations.json`,
          ],
          selection,
        });
      }
    }
    expect(run([5, 6, 7, 8], 6, 7).exitCode).toBe(7);
    for (const scheduled of [[5, 6], [6, 6, 8], [8]]) {
      const rejected = run(scheduled, 6);
      expect(rejected.exitCode).not.toBe(0);
      expect(rejected.stderr.toString()).toContain(
        "invalid Linux shard assignment"
      );
      expect(await readdir(runner)).toEqual([]);
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
