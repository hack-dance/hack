import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  stat,
  symlink,
  utimes,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  clearLooseEnvLayerWarningThrottle,
  LOOSE_ENV_LAYER_WARNING_INTERVAL_MS,
  looseEnvLayerWarning,
  reportLooseEnvLayerModes,
} from "../src/lib/env-layer-modes.ts";
import { fixProjectEnvFilePerms } from "../src/lib/secrets-hygiene.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const REPO_ROOT = resolve(import.meta.dir, "..");
const CLI_ENTRYPOINT = resolve(REPO_ROOT, "src/index.ts");
const dirs: string[] = [];

afterEach(async () => {
  for (const dir of dirs.splice(0)) {
    await chmod(dir, 0o700).catch(() => undefined);
    await rm(dir, { recursive: true, force: true });
  }
});

const SENTINEL = "synthetic-loose-layer-value";

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), prefix));
  dirs.push(dir);
  return dir;
}

async function runCli(opts: {
  readonly cwd: string;
  readonly hackHome: string;
  readonly args: readonly string[];
}): Promise<{
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
}> {
  const proc = Bun.spawn([process.execPath, CLI_ENTRYPOINT, ...opts.args], {
    cwd: opts.cwd,
    env: privateCliEnv({
      root: opts.hackHome,
      env: {
        HACK_HOME: opts.hackHome,
        HACK_GLOBAL_CONFIG_PATH: join(opts.hackHome, "hack.config.json"),
        NO_COLOR: "1",
      },
    }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [exitCode, stdout, stderr] = await Promise.all([
    proc.exited,
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
  ]);
  return { exitCode, stdout, stderr };
}

test("loose machine-local env files are reported once per 24h, by name and mode only (HACK-2165, HACK-3250)", async () => {
  const projectDir = await makeTempDir("hack-layer-modes-");
  const throttleDir = await makeTempDir("hack-layer-throttle-");
  const files: [string, number][] = [
    ["hack.env.local.yaml", 0o644],
    ["hack.env.qa.local.yaml", 0o600],
    [".env", 0o640],
    [".env.state.json", 0o644],
    ["hack.env.default.yaml", 0o644],
    // Committed templates hold no values and are never reported.
    [".env.example", 0o644],
    [".env.sample", 0o644],
  ];
  for (const [name, mode] of files) {
    await writeFile(join(projectDir, name), `KEY=${SENTINEL}\n`, { mode });
    await chmod(join(projectDir, name), mode);
  }
  const written: string[] = [];
  const write = (text: string) => written.push(text);
  const startMs = Date.UTC(2026, 0, 1, 12, 0, 0);

  await reportLooseEnvLayerModes({
    projectDir,
    write,
    now: startMs,
    throttleDir,
  });
  expect(written).toEqual([
    looseEnvLayerWarning({ name: ".env", mode: 0o640 }),
    looseEnvLayerWarning({ name: "hack.env.local.yaml", mode: 0o644 }),
  ]);
  expect(written[0]).toContain("plaintext env values");
  expect(written[1]).toContain("machine-local env values");
  expect(written.join("")).not.toContain(SENTINEL);
  expect(written[1]).toContain("mode 0644");

  // Within 24 hours, repeating the same loose files is suppressed.
  await reportLooseEnvLayerModes({
    projectDir,
    write,
    now: startMs + LOOSE_ENV_LAYER_WARNING_INTERVAL_MS - 10_000,
    throttleDir,
  });
  expect(written).toHaveLength(2);

  // A newly exposed file within the same 24-hour window warns immediately
  // without repeating already-reported files or resetting the window.
  await writeFile(join(projectDir, "hack.env.staging.local.yaml"), "X=1\n", {
    mode: 0o644,
  });
  await chmod(join(projectDir, "hack.env.staging.local.yaml"), 0o644);
  await reportLooseEnvLayerModes({
    projectDir,
    write,
    now: startMs + LOOSE_ENV_LAYER_WARNING_INTERVAL_MS - 1000,
    throttleDir,
  });
  expect(written).toHaveLength(3);
  expect(written[2]).toBe(
    looseEnvLayerWarning({ name: "hack.env.staging.local.yaml", mode: 0o644 })
  );

  // At 24 hours from the original warning, all currently loose files warn again.
  await reportLooseEnvLayerModes({
    projectDir,
    write,
    now: startMs + LOOSE_ENV_LAYER_WARNING_INTERVAL_MS,
    throttleDir,
  });
  expect(written).toHaveLength(6);

  // Clearing the throttle lets the next call report immediately.
  await clearLooseEnvLayerWarningThrottle({ projectDir, throttleDir });
  await reportLooseEnvLayerModes({
    projectDir,
    write,
    now: startMs + LOOSE_ENV_LAYER_WARNING_INTERVAL_MS + 1000,
    throttleDir,
  });
  expect(written).toHaveLength(9);
});

test("a loose layer's name never reaches a copyable command or the terminal raw (HACK-2165, HACK-3250)", async () => {
  const projectDir = await makeTempDir("hack-layer-modes-names-");
  const throttleDir = await makeTempDir("hack-layer-throttle-names-");
  const shell = "hack.env.;printf PWNED>proof;.local.yaml";
  const withEscape = "hack.env.\u001b[31mred.local.yaml";
  for (const name of [shell, withEscape]) {
    await writeFile(join(projectDir, name), "x: 1\n", { mode: 0o644 });
    await chmod(join(projectDir, name), 0o644);
  }
  const written: string[] = [];
  await reportLooseEnvLayerModes({
    projectDir,
    write: (text) => written.push(text),
    throttleDir,
  });
  const output = written.join("");
  expect(output).not.toContain("chmod");
  expect(output).not.toContain("hack doctor --fix");
  expect(output).toContain("hack env fix-perms");
  expect(output).not.toContain("\u001b");
  expect(output).toContain("\\u{1b}[31mred");
});

test("fixProjectEnvFilePerms sets loose project env files to 0600 and changes nothing else (HACK-3250)", async () => {
  const projectRoot = await makeTempDir("hack-fix-perms-");
  const projectDir = join(projectRoot, ".hack");
  const internalDir = join(projectDir, ".internal");
  const throttleDir = await makeTempDir("hack-fix-perms-throttle-");
  await mkdir(internalDir, { recursive: true });

  const localLayer = join(projectDir, "hack.env.local.yaml");
  const privateLayer = join(projectDir, "hack.env.qa.local.yaml");
  const dotenvFile = join(projectDir, ".env");
  const stateFile = join(projectDir, ".env.state.json");
  const envOverride = join(internalDir, "compose.env.override.yml");
  const committedLayer = join(projectDir, "hack.env.default.yaml");
  const configFile = join(projectDir, "hack.config.json");
  const outsideTarget = join(projectRoot, "outside-secret.txt");
  const symlinkPath = join(projectDir, "hack.env.link.local.yaml");

  await writeFile(localLayer, "version: 1\nvars:\n  FOO: bar\n", {
    mode: 0o644,
  });
  await chmod(localLayer, 0o644);
  await writeFile(privateLayer, "version: 1\nvars:\n  BAR: baz\n", {
    mode: 0o600,
  });
  await chmod(privateLayer, 0o600);
  await writeFile(dotenvFile, "LEGACY=value\n", { mode: 0o640 });
  await chmod(dotenvFile, 0o640);
  await writeFile(stateFile, "{}\n", { mode: 0o644 });
  await chmod(stateFile, 0o644);
  await writeFile(envOverride, "services: {}\n", { mode: 0o644 });
  await chmod(envOverride, 0o644);
  await writeFile(committedLayer, "version: 1\nvars:\n  PUBLIC: ok\n", {
    mode: 0o644,
  });
  await chmod(committedLayer, 0o644);
  await writeFile(configFile, '{"name":"perm-demo"}\n', { mode: 0o644 });
  await chmod(configFile, 0o644);
  await writeFile(outsideTarget, "keep-me-0644\n", { mode: 0o644 });
  await chmod(outsideTarget, 0o644);
  await symlink(outsideTarget, symlinkPath);

  const result = await fixProjectEnvFilePerms({
    projectRoot,
    projectDir,
    throttleDir,
  });

  expect(result.errors).toEqual([]);
  expect(result.fixed.map((item) => item.path)).toEqual([
    ".hack/.env",
    ".hack/.env.state.json",
    ".hack/.internal/compose.env.override.yml",
    ".hack/hack.env.local.yaml",
  ]);
  expect(result.alreadyPrivate.map((item) => item.path)).toEqual([
    ".hack/hack.env.qa.local.yaml",
  ]);
  expect(result.skipped).toEqual([
    {
      path: ".hack/hack.env.link.local.yaml",
      mode: null,
      reason: "not a regular file",
    },
  ]);

  // Fixed files are 0600 and retain exact contents.
  for (const path of [localLayer, dotenvFile, stateFile, envOverride]) {
    expect((await lstat(path)).mode & 0o777).toBe(0o600);
  }
  expect(await readFile(localLayer, "utf8")).toBe(
    "version: 1\nvars:\n  FOO: bar\n"
  );
  expect(await readFile(dotenvFile, "utf8")).toBe("LEGACY=value\n");

  // Non-target files, symlink target, and absent .gitignore remain untouched.
  expect((await stat(committedLayer)).mode & 0o777).toBe(0o644);
  expect((await stat(configFile)).mode & 0o777).toBe(0o644);
  expect((await stat(outsideTarget)).mode & 0o777).toBe(0o644);
  expect(
    await lstat(join(projectDir, ".gitignore")).catch(() => null)
  ).toBeNull();
});

test("fixProjectEnvFilePerms skips adoption-pinned overrides without changing their mode (HACK-3250, HACK-3259)", async () => {
  const projectRoot = await makeTempDir("hack-fix-perms-adopt-");
  const projectDir = join(projectRoot, ".hack");
  const internalDir = join(projectDir, ".internal");
  const throttleDir = await makeTempDir("hack-fix-perms-adopt-throttle-");
  await mkdir(join(internalDir, "legacy-compose-adoption-v1"), {
    recursive: true,
  });

  const envOverride = join(internalDir, "compose.env.override.yml");
  const localLayer = join(projectDir, "hack.env.local.yaml");
  await writeFile(envOverride, "services: {}\n", { mode: 0o644 });
  await chmod(envOverride, 0o644);
  await writeFile(localLayer, "version: 1\nvars:\n  A: b\n", { mode: 0o644 });
  await chmod(localLayer, 0o644);

  const result = await fixProjectEnvFilePerms({
    projectRoot,
    projectDir,
    throttleDir,
  });

  expect(result.fixed.map((item) => item.path)).toEqual([
    ".hack/hack.env.local.yaml",
  ]);
  expect((await lstat(localLayer)).mode & 0o777).toBe(0o600);
  expect((await lstat(envOverride)).mode & 0o777).toBe(0o644);
  expect(result.skipped).toHaveLength(1);
  expect(result.skipped[0]?.path).toBe(
    ".hack/.internal/compose.env.override.yml"
  );
  expect(result.skipped[0]?.reason).toContain("hack config adopt");
});

test("repeated host exec warns at most once in 24h and hack env fix-perms tightens files to 0600 (HACK-3250)", async () => {
  const projectRoot = await makeTempDir("hack-host-exec-perms-");
  const hackHome = await makeTempDir("hack-host-exec-home-");
  const projectDir = join(projectRoot, ".hack");
  await mkdir(projectDir, { recursive: true });
  await writeFile(
    join(projectDir, "hack.config.json"),
    `${JSON.stringify({ name: "host-exec-perms-test" }, null, 2)}\n`
  );
  await writeFile(
    join(projectDir, "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:latest\n"
  );
  const defaultLayer = join(projectDir, "hack.env.default.yaml");
  const localLayer = join(projectDir, "hack.env.local.yaml");
  await writeFile(
    defaultLayer,
    [
      "version: 1",
      "environment: default",
      "secretsprovider: project_key",
      "values:",
      "  global:",
      "    APP_NAME: demo",
      "",
    ].join("\n"),
    { mode: 0o644 }
  );
  await chmod(defaultLayer, 0o644);
  await writeFile(
    localLayer,
    [
      "version: 1",
      "environment: default",
      "secretsprovider: project_key",
      "values:",
      "  global:",
      "    LOCAL_TOKEN: plain-value",
      "",
    ].join("\n"),
    { mode: 0o644 }
  );
  await chmod(localLayer, 0o644);

  const first = await runCli({
    cwd: projectRoot,
    hackHome,
    args: ["host", "exec", "--", "/usr/bin/true"],
  });
  expect(first.exitCode).toBe(0);
  expect(first.stderr).toContain(".hack/hack.env.local.yaml");
  expect(first.stderr).toContain("hack env fix-perms");
  expect(first.stderr).not.toContain("hack doctor --fix");

  const second = await runCli({
    cwd: projectRoot,
    hackHome,
    args: ["host", "exec", "--", "/usr/bin/true"],
  });
  expect(second.exitCode).toBe(0);
  expect(second.stderr).not.toContain(".hack/hack.env.local.yaml");
  expect(second.stderr).not.toContain("hack env fix-perms");

  const fixRun = await runCli({
    cwd: projectRoot,
    hackHome,
    args: ["env", "fix-perms", "--json"],
  });
  expect(fixRun.exitCode).toBe(0);
  const parsed = JSON.parse(fixRun.stdout) as {
    readonly project: string;
    readonly fixed: readonly {
      readonly path: string;
      readonly previous_mode: string;
      readonly mode: string;
    }[];
    readonly errors: readonly unknown[];
  };
  expect(parsed.project).toBe("host-exec-perms-test");
  expect(parsed.fixed).toEqual([
    {
      path: ".hack/hack.env.local.yaml",
      previous_mode: "0644",
      mode: "0600",
    },
  ]);
  expect(parsed.errors).toEqual([]);
  expect((await lstat(localLayer)).mode & 0o777).toBe(0o600);
  expect((await lstat(defaultLayer)).mode & 0o777).toBe(0o644);

  const secondFix = await runCli({
    cwd: projectRoot,
    hackHome,
    args: ["env", "fix-perms"],
  });
  expect(secondFix.exitCode).toBe(0);
  expect(secondFix.stdout).toContain(
    "All project env files are already private (0600)."
  );
}, 30_000);

test("hack env fix-perms tightens legacy .hack/.env without requiring migration (HACK-3250)", async () => {
  const projectRoot = await makeTempDir("hack-legacy-fix-perms-");
  const hackHome = await makeTempDir("hack-legacy-fix-perms-home-");
  const projectDir = join(projectRoot, ".hack");
  await mkdir(projectDir, { recursive: true });
  await writeFile(
    join(projectDir, "hack.config.json"),
    `${JSON.stringify({ name: "legacy-perms-test" }, null, 2)}\n`
  );
  await writeFile(
    join(projectDir, "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:latest\n"
  );
  const legacyEnv = join(projectDir, ".env");
  await writeFile(legacyEnv, "LEGACY_SECRET=keep-exact-content\n", {
    mode: 0o644,
  });
  await chmod(legacyEnv, 0o644);

  const fixRun = await runCli({
    cwd: projectRoot,
    hackHome,
    args: ["env", "fix-perms"],
  });
  expect(fixRun.exitCode).toBe(0);
  expect(fixRun.stdout).toContain("Fixed .hack/.env (0644 -> 0600)");
  expect((await lstat(legacyEnv)).mode & 0o777).toBe(0o600);
  expect(await readFile(legacyEnv, "utf8")).toBe(
    "LEGACY_SECRET=keep-exact-content\n"
  );
  expect(
    await lstat(join(projectDir, "hack.env.default.yaml")).catch(() => null)
  ).toBeNull();
}, 15_000);

test("reportLooseEnvLayerModes falls back to in-process 24h throttle when throttleDir is unwritable (HACK-3250)", async () => {
  const projectDir = await makeTempDir("hack-layer-readonly-");
  const blocker = join(await makeTempDir("hack-layer-blocker-"), "not-a-dir");
  await writeFile(blocker, "file-not-directory\n");
  await writeFile(join(projectDir, "hack.env.local.yaml"), "x: 1\n", {
    mode: 0o644,
  });
  await chmod(join(projectDir, "hack.env.local.yaml"), 0o644);
  const written: string[] = [];
  const startMs = Date.UTC(2026, 1, 1, 12, 0, 0);

  await reportLooseEnvLayerModes({
    projectDir,
    write: (text) => written.push(text),
    now: startMs,
    throttleDir: blocker,
  });
  expect(written).toHaveLength(1);

  await reportLooseEnvLayerModes({
    projectDir,
    write: (text) => written.push(text),
    now: startMs + 60_000,
    throttleDir: blocker,
  });
  expect(written).toHaveLength(1);

  await reportLooseEnvLayerModes({
    projectDir,
    write: (text) => written.push(text),
    now: startMs + LOOSE_ENV_LAYER_WARNING_INTERVAL_MS,
    throttleDir: blocker,
  });
  expect(written).toHaveLength(2);
});

test("newly loose files stay throttled in-process when an existing disk stamp is read-only (HACK-3250)", async () => {
  const projectDir = await makeTempDir("hack-layer-modes-ro-existing-");
  const throttleDir = await makeTempDir("hack-layer-throttle-ro-existing-");
  const firstFile = join(projectDir, ".env");
  await writeFile(firstFile, `KEY=${SENTINEL}\n`, { mode: 0o644 });
  await chmod(firstFile, 0o644);

  const written: string[] = [];
  const write = (text: string) => written.push(text);
  const startMs = Date.UTC(2026, 0, 2, 12, 0, 0);

  await reportLooseEnvLayerModes({
    projectDir,
    write,
    now: startMs,
    throttleDir,
  });
  expect(written).toHaveLength(1);

  // Freeze the throttle directory so the existing stamp stays readable but cannot be updated.
  await chmod(throttleDir, 0o500);
  try {
    const secondFile = join(projectDir, ".env.qa");
    await writeFile(secondFile, `QA=${SENTINEL}\n`, { mode: 0o644 });
    await chmod(secondFile, 0o644);

    // First observation of the newly loose file warns once (and fails to update the disk stamp).
    await reportLooseEnvLayerModes({
      projectDir,
      write,
      now: startMs + 60_000,
      throttleDir,
    });
    expect(written).toHaveLength(2);
    expect(written[1]).toContain(".env.qa");

    // A consecutive call in the same process merges fallback entries with the disk stamp and stays silent.
    await reportLooseEnvLayerModes({
      projectDir,
      write,
      now: startMs + 120_000,
      throttleDir,
    });
    expect(written).toHaveLength(2);
  } finally {
    await chmod(throttleDir, 0o700).catch(() => undefined);
  }
});

test("fixProjectEnvFilePerms reports a symlinked .hack directory as an error without modifying targets (HACK-3250)", async () => {
  const projectRoot = await makeTempDir("hack-fix-perms-symlink-dir-");
  const outsideDir = await makeTempDir("hack-fix-perms-outside-");
  const targetFile = join(outsideDir, "hack.env.local.yaml");
  await writeFile(targetFile, "X=1\n", { mode: 0o644 });
  await chmod(targetFile, 0o644);
  const projectDir = join(projectRoot, ".hack");
  await symlink(outsideDir, projectDir);

  const result = await fixProjectEnvFilePerms({
    projectRoot,
    projectDir,
  });
  expect(result.fixed).toEqual([]);
  expect(result.errors).toEqual([
    {
      path: ".hack",
      mode: null,
      reason: ".hack is a symlink or not a directory",
    },
  ]);
  expect((await lstat(targetFile)).mode & 0o777).toBe(0o644);
});

test("concurrent reportLooseEnvLayerModes calls serialize and emit one warning (HACK-3250)", async () => {
  const projectDir = await makeTempDir("hack-layer-modes-concurrent-");
  const throttleDir = await makeTempDir("hack-layer-throttle-concurrent-");
  const envFile = join(projectDir, ".env");
  await writeFile(envFile, `KEY=${SENTINEL}\n`, { mode: 0o644 });
  await chmod(envFile, 0o644);

  const written: string[] = [];
  const startMs = Date.UTC(2026, 0, 2, 12, 0, 0);

  await Promise.all(
    Array.from({ length: 10 }, () =>
      reportLooseEnvLayerModes({
        projectDir,
        write: (text) => written.push(text),
        now: startMs,
        throttleDir,
      })
    )
  );

  expect(written).toHaveLength(1);
});

test("fixProjectEnvFilePerms reports unreadable .hack directory as an error (HACK-3250)", async () => {
  if (typeof process.getuid === "function" && process.getuid() === 0) {
    return;
  }
  const projectRoot = await makeTempDir("hack-fix-perms-unreadable-");
  const projectDir = join(projectRoot, ".hack");
  await mkdir(projectDir, { recursive: true });
  const envFile = join(projectDir, ".env");
  await writeFile(envFile, `KEY=${SENTINEL}\n`, { mode: 0o644 });
  await chmod(envFile, 0o644);

  await chmod(projectDir, 0o100);
  try {
    const result = await fixProjectEnvFilePerms({
      projectRoot,
      projectDir,
    });
    expect(result.fixed).toEqual([]);
    expect(result.errors.length).toBeGreaterThan(0);
    expect(result.errors[0]?.path).toBe(".hack");
  } finally {
    await chmod(projectDir, 0o700).catch(() => undefined);
  }
});

test("throttle stamp exceeding 16 KiB falls back to bounded marker and suppresses repeats (HACK-3250)", async () => {
  const projectDir = await makeTempDir("hack-layer-modes-oversized-");
  const throttleDir = await makeTempDir("hack-layer-throttle-oversized-");
  const pad = "overlay".repeat(8);
  const count = 320;
  for (let i = 0; i < count; i += 1) {
    const name = `hack.env.${pad}-${String(i).padStart(3, "0")}.local.yaml`;
    const path = join(projectDir, name);
    await writeFile(path, "version: 1\n", { mode: 0o644 });
    await chmod(path, 0o644);
  }

  const startMs = Date.UTC(2026, 0, 3, 12, 0, 0);
  const first: string[] = [];
  await reportLooseEnvLayerModes({
    projectDir,
    write: (text) => first.push(text),
    now: startMs,
    throttleDir,
  });
  expect(first).toHaveLength(count);

  const second: string[] = [];
  await reportLooseEnvLayerModes({
    projectDir,
    write: (text) => second.push(text),
    now: startMs + 60_000,
    throttleDir,
  });
  expect(second).toHaveLength(0);

  const afterWindow: string[] = [];
  await reportLooseEnvLayerModes({
    projectDir,
    write: (text) => afterWindow.push(text),
    now: startMs + LOOSE_ENV_LAYER_WARNING_INTERVAL_MS,
    throttleDir,
  });
  expect(afterWindow).toHaveLength(count);
});

test("stale throttle lock in read-only directory falls back without hanging (HACK-3250)", async () => {
  if (typeof process.getuid === "function" && process.getuid() === 0) {
    return;
  }
  const projectDir = await makeTempDir("hack-layer-modes-stale-ro-");
  const throttleDir = await makeTempDir("hack-layer-throttle-stale-ro-");
  const envFile = join(projectDir, ".env");
  await writeFile(envFile, `KEY=${SENTINEL}\n`, { mode: 0o644 });
  await chmod(envFile, 0o644);

  const canonicalProjectDir = await realpath(projectDir);
  const hash = createHash("sha256")
    .update(canonicalProjectDir)
    .digest("hex")
    .slice(0, 32);
  const lockPath = join(throttleDir, `${hash}.stamp.lock`);
  await writeFile(lockPath, "");
  const staleTime = new Date(Date.now() - 120_000);
  await utimes(lockPath, staleTime, staleTime);

  await chmod(throttleDir, 0o500);
  try {
    const written: string[] = [];
    const startMs = Date.UTC(2026, 0, 4, 12, 0, 0);
    await reportLooseEnvLayerModes({
      projectDir,
      write: (text) => written.push(text),
      now: startMs,
      throttleDir,
    });
    expect(written).toHaveLength(1);

    // Second call uses the in-process fallback and stays silent without hanging.
    await reportLooseEnvLayerModes({
      projectDir,
      write: (text) => written.push(text),
      now: startMs + 60_000,
      throttleDir,
    });
    expect(written).toHaveLength(1);
  } finally {
    await chmod(throttleDir, 0o700).catch(() => undefined);
  }
}, 5000);
