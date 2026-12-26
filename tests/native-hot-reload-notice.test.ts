import { expect, test } from "bun:test";
import {
  mkdirSync,
  mkdtempSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  emitPoolHotReloadIgnoreWarnings,
  emitProjectHotReloadIgnoreWarnings,
  inspectProjectHotReloadIgnore,
  NATIVE_HOT_RELOAD_FORCED_COST,
  NATIVE_HOT_RELOAD_SETTING,
  NATIVE_HOT_RELOAD_SKIP_SETTING,
  nativeHotReloadEnvironment,
  nativeHotReloadNoticeFromPool,
  PROJECT_HOT_RELOAD_IGNORE_REL,
  parseNativeHotReloadNotice,
  parseNativeHotReloadSkip,
  poolProjectShareRoots,
  renderNativeHotReloadNotice,
} from "../src/backends/native-hot-reload-notice.ts";
import { checkNativeSourceSize } from "../src/lib/doctor-native-source.ts";

test("HACK-2409: the pool's plain default yields no hot-reload notice", () => {
  expect(
    nativeHotReloadNoticeFromPool({ hot_reload: { state: "on" } })
  ).toBeNull();
  expect(nativeHotReloadNoticeFromPool({ hot_reload: null })).toBeNull();
  expect(nativeHotReloadNoticeFromPool({ phase: "running" })).toBeNull();
  expect(nativeHotReloadNoticeFromPool(null)).toBeNull();
});

test("HACK-2409: a notice is two known names and a bounded number, and the runtime's text is never printed", () => {
  const pool = {
    hot_reload: {
      state: "off",
      reason: "large_share",
      limit: 100_000,
      message: "synthetic-private-value",
    },
  };
  const notice = nativeHotReloadNoticeFromPool(pool);
  expect(notice).toEqual({
    state: "off",
    reason: "large_share",
    limit: 100_000,
  });
  const line = renderNativeHotReloadNotice(notice!);
  expect(line).not.toContain("synthetic-private-value");
  expect(line).toContain("more than 100,000 files and folders");
  expect(line).toContain("HACK_NATIVE_HOT_RELOAD=on");
  expect(line).toContain("localDirectories");
  expect(line).not.toContain("\n");

  for (const refused of [
    { state: "off", reason: "large_share", limit: 0 },
    { state: "off", reason: "large_share", limit: 1.5 },
    { state: "off", reason: "large_share", limit: "20000" },
    { state: "off", reason: "large_share", limit: 100_000_001 },
    { state: "off", reason: "other", limit: 1 },
    { state: "paused", reason: "setting", limit: 1 },
    // On without a setting is the default the runtime does not report.
    { state: "on", reason: "large_share", limit: 1 },
    { state: "off", reason: "setting", limit: 1, extra: true },
    { state: "off", reason: "setting" },
    "off",
    null,
  ]) {
    expect(parseNativeHotReloadNotice(refused)).toBeNull();
  }
});

test("HACK-2409: off by setting and forced on each say what was chosen", () => {
  expect(
    renderNativeHotReloadNotice({
      state: "off",
      reason: "setting",
      limit: 100_000,
    })
  ).toContain("HACK_NATIVE_HOT_RELOAD=off");
  const forced = renderNativeHotReloadNotice({
    state: "on",
    reason: "setting",
    limit: 100_000,
  });
  expect(forced).toContain("forced on (HACK_NATIVE_HOT_RELOAD=on)");
  expect(forced).toContain("more than 100,000 files and folders");
  // The user who forces it is told the cost of the choice.
  expect(forced).toContain(NATIVE_HOT_RELOAD_FORCED_COST);
  expect(forced).toContain("30 seconds");
});

test("HACK-3322: HACK_NATIVE_HOT_RELOAD_SKIP validates literal rules and forwards only on runtime up", () => {
  expect(parseNativeHotReloadSkip(undefined)).toBeNull();
  expect(parseNativeHotReloadSkip("")).toBeNull();
  expect(
    parseNativeHotReloadSkip(
      " /build , dist, !apps/web/dist , !.cache/generated/ , c# , /#cache "
    )
  ).toBe("/build,dist,!apps/web/dist,!.cache/generated/,c#,/#cache");

  for (const boot of [
    ["runtime", "up"],
    ["direct-vmm", "project", "up"],
  ]) {
    expect(
      nativeHotReloadEnvironment(boot, {
        [NATIVE_HOT_RELOAD_SETTING]: "on",
        [NATIVE_HOT_RELOAD_SKIP_SETTING]: "/build, target",
      })
    ).toEqual({
      [NATIVE_HOT_RELOAD_SETTING]: "on",
      [NATIVE_HOT_RELOAD_SKIP_SETTING]: "/build,target",
    });
  }

  for (const request of [
    ["runtime", "status"],
    ["direct-vmm", "project", "restart"],
  ]) {
    expect(
      nativeHotReloadEnvironment(request, {
        [NATIVE_HOT_RELOAD_SKIP_SETTING]: "/build",
      })
    ).toEqual({});
  }

  for (const refused of [
    " ",
    ",",
    "dist,",
    "dist,,build",
    "!",
    "/",
    "./",
    "..",
    "a/../b",
    "a//b",
    "*.log",
    "foo?.ts",
    "a\\b",
    "a\nb",
  ]) {
    expect(() => parseNativeHotReloadSkip(refused)).toThrow();
  }
});

test("HACK-3391: inspectProjectHotReloadIgnore handles BOM, # folder names, inline comments, dead negations, and bad ignore files", () => {
  const root = mkdtempSync(join(tmpdir(), "hack-ignore-inspect-"));
  try {
    // 1. Missing file -> silent.
    expect(inspectProjectHotReloadIgnore(root)).toEqual([]);

    // 2. Valid file with UTF-8 BOM, full-line `#` comments, `#` in folder names, and
    //    reachable negations -> silent.
    const valid = join(root, "valid");
    mkdirSync(join(valid, ".hack"), { recursive: true });
    writeFileSync(
      join(valid, PROJECT_HOT_RELOAD_IGNORE_REL),
      "\uFEFF# full-line comment\n\ndist\n!apps/web/dist\nc#\n/#cache\n!.cache\n!.cache/generated\n"
    );
    expect(inspectProjectHotReloadIgnore(valid)).toEqual([]);

    // 3. Oversized (> 64 KiB) -> warning.
    const oversized = join(root, "oversized");
    mkdirSync(join(oversized, ".hack"), { recursive: true });
    writeFileSync(
      join(oversized, PROJECT_HOT_RELOAD_IGNORE_REL),
      `${"a".repeat(64 * 1024 + 16)}\n`
    );
    expect(inspectProjectHotReloadIgnore(oversized)).toEqual([
      ".hack/hot-reload-ignore was ignored because it exceeds the 64 KiB size limit.",
    ]);

    // 4. Non-UTF-8 -> warning.
    const badUtf8 = join(root, "bad-utf8");
    mkdirSync(join(badUtf8, ".hack"), { recursive: true });
    writeFileSync(
      join(badUtf8, PROJECT_HOT_RELOAD_IGNORE_REL),
      Buffer.from([0xff, 0xfe, 0x64, 0x69, 0x73, 0x74, 0x0a])
    );
    expect(inspectProjectHotReloadIgnore(badUtf8)).toEqual([
      ".hack/hot-reload-ignore was ignored because it is not valid UTF-8.",
    ]);

    // 5. Symlinked file and symlinked `.hack` -> warnings.
    const outside = join(root, "outside");
    writeFileSync(outside, "dist\n");
    const symFile = join(root, "sym-file");
    mkdirSync(join(symFile, ".hack"), { recursive: true });
    symlinkSync(outside, join(symFile, PROJECT_HOT_RELOAD_IGNORE_REL));
    expect(inspectProjectHotReloadIgnore(symFile)).toEqual([
      ".hack/hot-reload-ignore was ignored because it is a symlink or not a regular file.",
    ]);

    const symDir = join(root, "sym-dir");
    mkdirSync(symDir, { recursive: true });
    symlinkSync(join(valid, ".hack"), join(symDir, ".hack"));
    expect(inspectProjectHotReloadIgnore(symDir)).toEqual([
      ".hack/hot-reload-ignore was ignored because .hack is a symlink.",
    ]);

    // 6. Non-regular directory at `.hack/hot-reload-ignore` -> warning.
    const nonReg = join(root, "non-reg");
    mkdirSync(join(nonReg, PROJECT_HOT_RELOAD_IGNORE_REL), { recursive: true });
    expect(inspectProjectHotReloadIgnore(nonReg)).toEqual([
      ".hack/hot-reload-ignore was ignored because it is a symlink or not a regular file.",
    ]);

    // 7. Inline `#` comments + invalid lines + >64 rules + unreachable negations -> all reported.
    const badLinesAndCap = join(root, "bad-and-cap");
    mkdirSync(join(badLinesAndCap, ".hack"), { recursive: true });
    const lines = [
      "dist # inline comment",
      "*.log",
      "../escape",
      "!.cache/generated",
      ...Array.from({ length: 65 }, (_, i) => `dir-${i}`),
    ];
    writeFileSync(
      join(badLinesAndCap, PROJECT_HOT_RELOAD_IGNORE_REL),
      `${lines.join("\n")}\n`
    );
    const emitted: string[] = [];
    emitProjectHotReloadIgnoreWarnings(badLinesAndCap, (msg) =>
      emitted.push(msg)
    );
    expect(emitted).toHaveLength(4);
    expect(emitted[0]).toContain("inline # comments");
    expect(emitted[0]).toContain("line(s) 1");
    expect(emitted[1]).toContain("2 invalid rule(s)");
    expect(emitted[1]).toContain("line(s) 2, 3");
    expect(emitted[2]).toContain("2 extra rule(s)");
    expect(emitted[3]).toContain('line 4 ("!.cache/generated")');
    expect(emitted[3]).toContain('parent directory ".cache" is ignored');
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("HACK-3391: hack up and hack doctor inspect .hack/hot-reload-ignore across all pool share roots", async () => {
  const root = mkdtempSync(join(tmpdir(), "hack-doctor-ignore-"));
  const home = join(root, "native-home");
  const projectA = join(root, "project-a");
  const projectB = join(root, "project-b");
  mkdirSync(home, { recursive: true });
  mkdirSync(join(projectA, ".hack"), { recursive: true });
  mkdirSync(join(projectB, ".hack"), { recursive: true });
  const stubRuntime = {
    binary: "/usr/bin/true",
    home,
    source: "env" as const,
  };
  const stubInvoke = async () => ({
    schema_version: 1,
    kind: "native_source_size",
    total_bytes: 1024,
    file_count: 2,
    limit_bytes: 128 * 1024 * 1024,
    maximum_limit_bytes: 512 * 1024 * 1024,
    limit_origin: "default",
    within_limit: true,
    largest_directories: [],
    largest_files: [],
  });
  try {
    // Clean ignore file in project A, broken ignore file in secondary pool share B.
    writeFileSync(
      join(projectA, PROJECT_HOT_RELOAD_IGNORE_REL),
      "\uFEFFdist\nc#\n"
    );
    writeFileSync(
      join(projectB, PROJECT_HOT_RELOAD_IGNORE_REL),
      "!.cache/generated\n"
    );

    const pool = {
      project_share: { project: projectA },
      additional_project_shares: [{ project: projectB }],
    };
    expect(poolProjectShareRoots(pool, projectA)).toEqual([projectA, projectB]);

    // `hack up` warning helper checks every share root in the pool and labels other shares.
    const upWarnings: string[] = [];
    emitPoolHotReloadIgnoreWarnings(pool, projectA, (msg) =>
      upWarnings.push(msg)
    );
    expect(upWarnings).toHaveLength(1);
    expect(upWarnings[0]).toContain(`[${projectB}]`);
    expect(upWarnings[0]).toContain("!.cache/generated");

    // `hack doctor` with only clean project A stays "ok".
    const clean = await checkNativeSourceSize({
      runtime: stubRuntime,
      projectRoot: projectA,
      invoke: stubInvoke as never,
    });
    expect(clean.status).toBe("ok");
    expect(clean.message).not.toContain("hot-reload-ignore");

    // `hack doctor` with pool share roots warns about secondary share B too.
    const multiShare = await checkNativeSourceSize({
      runtime: stubRuntime,
      projectRoot: projectA,
      shareRoots: poolProjectShareRoots(pool, projectA),
      invoke: stubInvoke as never,
    });
    expect(multiShare.status).toBe("warn");
    expect(multiShare.message).toContain(`[${projectB}]`);
    expect(multiShare.message).toContain("!.cache/generated");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
