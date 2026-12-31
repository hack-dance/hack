import { expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

const SCRIPT = "packages/runtime-core/src/provider/guest-memory-return.sh";
const IDLE_STAT = "cpu  100 0 100 100000 0 0 0 0 0 0\n";

type Paths = {
  readonly fadvise: string;
  readonly order: string;
  readonly compact: string;
  readonly stat: string;
  readonly status: string;
  readonly marker: string;
  readonly owner: string;
  readonly boot: string;
};

/**
 * Runs the guest script against stand-in files. By default runs one cycle with zero-second
 * sleeps, at most three windows, and `quietTicks` busy ticks allowed per window. When
 * `statSteps` is supplied, installs a fake `sleep` on PATH that advances `/proc/stat`
 * through each busy-tick total and logs every sleep duration and compaction cycle.
 */
async function run(opts: {
  readonly paths: Paths;
  readonly quietTicks: number;
  readonly rearmTicks?: number;
  readonly maxWindows?: number;
  readonly maxCycles?: number;
  readonly identity?: readonly [string, string];
  readonly shell?: string;
  readonly statSteps?: readonly number[];
}): Promise<{ exitCode: number; stdout: string; events: readonly string[] }> {
  const realTimings = opts.statSteps !== undefined;
  // Every stand-in must replace exactly one place in the script. A target that is no
  // longer there would leave the script pointing at the real system file.
  const swaps: readonly (readonly [string, string])[] = [
    ["/usr/bin/fadvise", `"${opts.paths.fadvise}"`],
    [
      "order_file=/sys/module/page_reporting/parameters/page_reporting_order",
      `order_file=${opts.paths.order}`,
    ],
    [
      "compact_file=/proc/sys/vm/compact_memory",
      `compact_file=${opts.paths.compact}`,
    ],
    ["stat_file=/proc/stat", `stat_file=${opts.paths.stat}`],
    [
      "status_file=/run/hack-local/memory-return.status",
      `status_file=${opts.paths.status}`,
    ],
    [
      "marker_file=/run/hack-local/memory-return.started",
      `marker_file=${opts.paths.marker}`,
    ],
    ["/storage/.hack-local-owner", opts.paths.owner],
    ["/proc/sys/kernel/random/boot_id", opts.paths.boot],
    [
      "window_seconds=10",
      realTimings ? "window_seconds=10" : "window_seconds=0",
    ],
    ["max_windows=60", `max_windows=${opts.maxWindows ?? 3}`],
    ["quiet_windows=3", "quiet_windows=2"],
    ["quiet_ticks=$((window_seconds * 15))", `quiet_ticks=${opts.quietTicks}`],
    [
      "idle_watch_seconds=60",
      realTimings ? "idle_watch_seconds=60" : "idle_watch_seconds=0",
    ],
    [
      "rearm_ticks=$((idle_watch_seconds * 15))",
      `rearm_ticks=${opts.rearmTicks ?? opts.quietTicks}`,
    ],
    ["max_cycles=0", `max_cycles=${opts.maxCycles ?? 1}`],
  ];
  let script = await Bun.file(SCRIPT).text();
  for (const [from, to] of swaps) {
    expect(script.split(from).length, from).toBe(2);
    script = script.replace(from, to);
  }

  let env: Record<string, string | undefined> | undefined;
  let eventLogPath: string | undefined;
  let fakeBinRoot: string | undefined;
  if (opts.statSteps !== undefined) {
    fakeBinRoot = await mkdtemp(join(tmpdir(), "hack-guest-memory-bin-"));
    const sleepPath = join(fakeBinRoot, "sleep");
    const stepsPath = join(fakeBinRoot, "steps");
    const indexPath = join(fakeBinRoot, "index");
    eventLogPath = join(fakeBinRoot, "events");
    await writeFile(stepsPath, `${opts.statSteps.join("\n")}\n`);
    await writeFile(indexPath, "0\n");
    await writeFile(eventLogPath, "");
    await writeFile(
      sleepPath,
      [
        "#!/bin/sh",
        'if test -s "$HACK_TEST_COMPACT"; then',
        '  printf "compacted\\n" >> "$HACK_TEST_EVENTS"',
        '  : > "$HACK_TEST_COMPACT"',
        "fi",
        'printf "%s\\n" "$1" >> "$HACK_TEST_EVENTS"',
        'idx=$(cat "$HACK_TEST_INDEX")',
        "idx=$((idx + 1))",
        'printf "%s\\n" "$idx" > "$HACK_TEST_INDEX"',
        'next=$(sed -n "${idx}p" "$HACK_TEST_STEPS")',
        'if test -n "$next"; then',
        '  printf "cpu  %s 0 0 100000 0 0 0 0 0 0\\n" "$next" > "$HACK_TEST_STAT"',
        "fi",
        "",
      ].join("\n"),
      { mode: 0o755 }
    );
    env = {
      ...process.env,
      PATH: `${fakeBinRoot}:${process.env.PATH ?? ""}`,
      HACK_TEST_COMPACT: opts.paths.compact,
      HACK_TEST_EVENTS: eventLogPath,
      HACK_TEST_INDEX: indexPath,
      HACK_TEST_STEPS: stepsPath,
      HACK_TEST_STAT: opts.paths.stat,
    };
  }

  try {
    const result = spawnSyncBounded(
      [
        opts.shell ?? "sh",
        "-c",
        script,
        "guest-memory-return",
        ...(opts.identity ?? ["owner-token", "boot-id"]),
      ],
      { timeout: 10_000, ...(env ? { env } : {}) }
    );
    const rawEvents = eventLogPath
      ? (await readFile(eventLogPath, "utf8")).trim()
      : "";
    return {
      exitCode: result.exitCode,
      stdout: result.stdout.toString(),
      events: rawEvents ? rawEvents.split("\n") : [],
    };
  } finally {
    if (fakeBinRoot) {
      await rm(fakeBinRoot, { recursive: true, force: true });
    }
  }
}

async function fixture(): Promise<{ root: string; paths: Paths }> {
  const root = await mkdtemp(join(tmpdir(), "hack-guest-memory-"));
  const paths = {
    fadvise: join(root, "fadvise"),
    order: join(root, "order"),
    compact: join(root, "compact"),
    stat: join(root, "stat"),
    status: join(root, "status"),
    marker: join(root, "started"),
    owner: join(root, "owner"),
    boot: join(root, "boot"),
  };
  await writeFile(paths.owner, "owner-token\n");
  await writeFile(paths.boot, "boot-id\n");
  await writeFile(paths.order, "9\n");
  await writeFile(paths.compact, "");
  await writeFile(paths.stat, IDLE_STAT);
  return { root, paths };
}

test("a quiet guest reports smaller free blocks and compacts once", async () => {
  const { root, paths } = await fixture();
  try {
    const result = await run({ paths, quietTicks: 10 });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe(
      "memory-return-v1 order=2 compaction=done windows=2\n"
    );
    expect(await readFile(paths.order, "utf8")).toBe("2\n");
    expect(await readFile(paths.compact, "utf8")).toBe("1\n");
    expect(await readFile(paths.status, "utf8")).toBe(result.stdout);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("a guest that never goes quiet is left alone after the bound, and says so", async () => {
  const { root, paths } = await fixture();
  try {
    // No window can have fewer than zero busy ticks, so no window counts as quiet.
    const result = await run({ paths, quietTicks: 0 });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe(
      "memory-return-v1 order=2 compaction=gave-up windows=3\n"
    );
    expect(await readFile(paths.compact, "utf8")).toBe("");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("a kernel without either knob is not an error", async () => {
  const { root, paths } = await fixture();
  try {
    await rm(paths.order);
    await rm(paths.compact);
    const result = await run({ paths, quietTicks: 10 });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe(
      "memory-return-v1 order=unavailable compaction=unavailable windows=0\n"
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("a refused write is recorded and does not fail the start", async () => {
  const { root, paths } = await fixture();
  try {
    // A directory passes the writable test and refuses the write.
    await rm(paths.order);
    await rm(paths.compact);
    await mkdir(paths.order);
    await mkdir(paths.compact);
    const result = await run({ paths, quietTicks: 10 });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe(
      "memory-return-v1 order=refused compaction=refused windows=2\n"
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("unreadable CPU counters end the wait without compacting", async () => {
  const { root, paths } = await fixture();
  try {
    await rm(paths.stat);
    const result = await run({ paths, quietTicks: 10 });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe(
      "memory-return-v1 order=2 compaction=unreadable windows=1\n"
    );
    expect(await readFile(paths.compact, "utf8")).toBe("");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("another pool's guest or a later boot is left untouched", async () => {
  const { root, paths } = await fixture();
  try {
    for (const identity of [
      ["other-token", "boot-id"],
      ["owner-token", "later-boot"],
    ] as const) {
      const result = await run({ paths, quietTicks: 10, identity });
      expect(result.exitCode).toBe(0);
      expect(result.stdout).toBe("");
    }
    expect(await readFile(paths.order, "utf8")).toBe("9\n");
    expect(await readFile(paths.compact, "utf8")).toBe("");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("engine page advice is boot-bound, once only and best effort", async () => {
  const { root, paths } = await fixture();
  try {
    const calls = join(root, "calls");
    await writeFile(
      paths.fadvise,
      `#!/bin/sh\nprintf '%s\\n' "$*" >> "${calls}"\necho refused\nexit 1\n`,
      { mode: 0o755 }
    );
    await run({ paths, quietTicks: 10, identity: ["other-token", "boot-id"] });
    await run({ paths, quietTicks: 10, identity: ["owner-token", "stale"] });
    const first = await run({ paths, quietTicks: 10 });
    expect(first.exitCode).toBe(0);
    expect(first.stdout).toBe(
      "memory-return-v1 order=2 compaction=done windows=2\n"
    );
    await writeFile(paths.compact, "");
    const second = await run({ paths, quietTicks: 10 });
    expect(second.exitCode).toBe(0);
    expect(second.stdout).toBe("");
    expect(await readFile(paths.compact, "utf8")).toBe("");
    expect((await readFile(calls, "utf8")).trim().split("\n")).toEqual([
      "-a dontneed /opt/hack-engine/dockerd",
      "-a dontneed /opt/hack-engine/containerd",
      "-a dontneed /opt/hack-engine/docker",
    ]);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("re-arms compaction after post-boot activity settles and sleeps 60 s while idle", async () => {
  const { root, paths } = await fixture();
  try {
    // Initial busy total from IDLE_STAT is 200 (100 user + 100 sys).
    // Cycle 1: 205 (d=5, quiet=1), 208 (d=3, quiet=2 -> compact!).
    // Idle watch (60 s): 210 (d=2 < 20, stay idle), 250 (d=40 >= 20, re-arm!).
    // Cycle 2: 252 (d=2, quiet=1), 254 (d=2, quiet=2 -> compact again!).
    const result = await run({
      paths,
      quietTicks: 10,
      rearmTicks: 20,
      maxCycles: 2,
      statSteps: [205, 208, 210, 250, 252, 254],
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe(
      [
        "memory-return-v1 order=2 compaction=done windows=2",
        "memory-return-v1 order=2 compaction=done windows=2",
        "",
      ].join("\n")
    );
    expect(result.events).toEqual([
      "10",
      "10",
      "compacted",
      "60",
      "60",
      "10",
      "10",
    ]);
    expect(await readFile(paths.compact, "utf8")).toBe("1\n");
    expect(await readFile(paths.status, "utf8")).toBe(
      "memory-return-v1 order=2 compaction=done windows=2\n"
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("re-arms compaction after a gave-up busy burst settles back down", async () => {
  const { root, paths } = await fixture();
  try {
    // Initial busy total is 200.
    // Cycle 1 (max_windows=2): 220 (d=20 >= 10), 240 (d=20 >= 10) -> gave-up.
    // Busy watch (60 s): 280 (d=40 >= 20, still busy), 285 (d=5 < 20, re-arm!).
    // Cycle 2: 287 (d=2, quiet=1), 289 (d=2, quiet=2 -> compact!).
    const result = await run({
      paths,
      quietTicks: 10,
      rearmTicks: 20,
      maxWindows: 2,
      maxCycles: 2,
      statSteps: [220, 240, 280, 285, 287, 289],
    });
    expect(result.exitCode).toBe(0);
    expect(result.stdout).toBe(
      [
        "memory-return-v1 order=2 compaction=gave-up windows=2",
        "memory-return-v1 order=2 compaction=done windows=2",
        "",
      ].join("\n")
    );
    expect(result.events).toEqual(["10", "10", "60", "60", "10", "10"]);
    expect(await readFile(paths.compact, "utf8")).toBe("1\n");
    expect(await readFile(paths.status, "utf8")).toBe(
      "memory-return-v1 order=2 compaction=done windows=2\n"
    );
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("reads /proc/stat with shell builtins and works across POSIX shells", async () => {
  const script = await Bun.file(SCRIPT).text();
  expect(script).not.toContain("awk");

  for (const shell of ["sh", "bash"]) {
    const { root, paths } = await fixture();
    try {
      const result = await run({ paths, quietTicks: 10, shell });
      expect(result.exitCode, shell).toBe(0);
      expect(result.stdout, shell).toBe(
        "memory-return-v1 order=2 compaction=done windows=2\n"
      );
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  }
});
