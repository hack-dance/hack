import { expect, test } from "bun:test";
import {
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  readFile,
  rename,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import {
  classifyDockerListResult,
  cleanupOwnedScratch,
  createExclusivePrivateScratch,
  evaluateQualificationOutcome,
  formatQualificationSummary,
  inspectTarArchiveEntries,
  OFFICIAL_LINUX_V4_PINS,
  parseQualificationArgs,
  preserveDistBinaries,
  redactText,
  renderMockReleasePreloadScript,
  STAGED_V5_ARCHIVE_NAME,
  STAGED_V5_VERSION,
  shouldRunV4UpgradeQualification,
  summarizeSafeUnrecognizedEvents,
  verifyUpgradeCheckCompanionsReport,
} from "../scripts/linux-v4-upgrade-qualification.ts";
import { isRecord } from "../src/lib/guards.ts";

const WORKFLOW_PATH = resolve(
  import.meta.dir,
  "../.github/workflows/linux-first-run.yml"
);

test("pins exact official Linux x86_64 v4.3.0 and v4.3.1 release archives", () => {
  expect(OFFICIAL_LINUX_V4_PINS["4.3.0"]).toEqual({
    version: "4.3.0",
    filename: "hack-4.3.0-linux-x86_64.tar.gz",
    url: "https://github.com/hack-dance/hack/releases/download/v4.3.0/hack-4.3.0-linux-x86_64.tar.gz",
    bytes: 128_144_768,
    sha256: "a5df15bc84b93810d9de3f3795b5f66d082fb7c4e09bfc34f8e1160e4d743007",
  });
  expect(OFFICIAL_LINUX_V4_PINS["4.3.1"]).toEqual({
    version: "4.3.1",
    filename: "hack-4.3.1-linux-x86_64.tar.gz",
    url: "https://github.com/hack-dance/hack/releases/download/v4.3.1/hack-4.3.1-linux-x86_64.tar.gz",
    bytes: 128_144_847,
    sha256: "30821047f0f91a0480215ffd7c0dcc0b2ff21554f3c5f00028fbae7759442d09",
  });
  expect(STAGED_V5_VERSION).toBe("5.0.0");
  expect(STAGED_V5_ARCHIVE_NAME).toBe("hack-5.0.0-linux-x86_64.tar.gz");
});

test("parseQualificationArgs validates flags, absolute paths, and rejects removed --staged-out", () => {
  expect(parseQualificationArgs(["--scratch", "/tmp/v4-qual"])).toEqual({
    scratch: "/tmp/v4-qual",
    stagedDir: null,
    cacheDir: null,
    versions: ["4.3.0", "4.3.1"],
    keep: false,
  });

  expect(
    parseQualificationArgs([
      "--scratch",
      "/tmp/v4-qual",
      "--staged-dir",
      "/tmp/v4-stage",
      "--cache-dir",
      "/tmp/v4-cache",
      "--versions",
      "4.3.1,4.3.1",
      "--keep",
    ])
  ).toEqual({
    scratch: "/tmp/v4-qual",
    stagedDir: "/tmp/v4-stage",
    cacheDir: "/tmp/v4-cache",
    versions: ["4.3.1"],
    keep: true,
  });

  expect(() => parseQualificationArgs([])).toThrow(/--scratch must be/);
  expect(() => parseQualificationArgs(["--scratch", "relative/dir"])).toThrow(
    /--scratch must be/
  );
  expect(() =>
    parseQualificationArgs([
      "--scratch",
      "/tmp/v4-qual",
      "--staged-out",
      "/tmp/a",
    ])
  ).toThrow(/Unknown argument/);
  expect(() =>
    parseQualificationArgs([
      "--scratch",
      "/tmp/v4-qual",
      "--staged-dir",
      "relative/stage",
    ])
  ).toThrow(/--staged-dir must be/);
  expect(() =>
    parseQualificationArgs(["--scratch", "/tmp/v4-qual", "--versions", "4.2.0"])
  ).toThrow(/--versions must be/);
  expect(() =>
    parseQualificationArgs(["--scratch", "/tmp/v4-qual", "--bogus"])
  ).toThrow(/Unknown argument/);
});

test("shouldRunV4UpgradeQualification scopes PRs to upgrade, updater, and installer paths", () => {
  const positivePaths = [
    "scripts/linux-v4-upgrade-qualification.ts",
    "tests/linux-v4-upgrade-qualification.test.ts",
    "docs/qualification/v4-upgrade.md",
    ".github/workflows/linux-first-run.yml",
    "src/commands/update.ts",
    "src/commands/upgrade.ts",
    "src/lib/self-update.ts",
    "src/lib/release-install.ts",
    "src/lib/release-staging.ts",
    "src/lib/install-companions.ts",
    "src/lib/upgrade-check-probes.ts",
    "scripts/build-release.ts",
    "scripts/build-rust-cli.ts",
    "packages/hack-cli/src/launcher.rs",
    "src/lib/cli-executable.ts",
    "scripts/build-config-compiler.ts",
    "scripts/build-lifecycle-supervisor.ts",
    "scripts/install.sh",
    "scripts/installer/channel.ts",
    "install.sh",
    "tests/v4-updater-compat.test.ts",
    "tests/upgrade-installer.test.ts",
  ];
  for (const path of positivePaths) {
    expect(shouldRunV4UpgradeQualification([path]), path).toBe(true);
  }

  const negativePaths = [
    "README.md",
    "src/commands/ps.ts",
    "src/lib/global-status.ts",
    "docs/versions/v5/install.md",
    "tests/cli-help.test.ts",
  ];
  expect(shouldRunV4UpgradeQualification(negativePaths)).toBe(false);
  expect(shouldRunV4UpgradeQualification([])).toBe(false);
});

test("inspectTarArchiveEntries accepts rooted regular trees and fails closed on unsafe entries", () => {
  expect(
    inspectTarArchiveEntries({
      rootName: "hack-4.3.0-release",
      namesText: [
        "hack-4.3.0-release/",
        "hack-4.3.0-release/hack",
        "hack-4.3.0-release/install.sh",
        "./hack-4.3.0-release/SHA256SUMS",
      ].join("\n"),
      detailsText: [
        "drwxr-xr-x 0/0 0 2026-01-01 00:00 hack-4.3.0-release/",
        "-rwxr-xr-x 0/0 100 2026-01-01 00:00 hack-4.3.0-release/hack",
        "-rwxr-xr-x 0/0 100 2026-01-01 00:00 hack-4.3.0-release/install.sh",
        "-rw-r--r-- 0/0 100 2026-01-01 00:00 hack-4.3.0-release/SHA256SUMS",
      ].join("\n"),
    })
  ).toEqual({ ok: true });

  expect(
    inspectTarArchiveEntries({
      rootName: "hack-4.3.0-release",
      namesText: "",
      detailsText: "",
    }).ok
  ).toBe(false);

  expect(
    inspectTarArchiveEntries({
      rootName: "hack-4.3.0-release",
      namesText: "hack-4.3.0-release/../escape",
      detailsText:
        "-rw-r--r-- 0/0 1 2026-01-01 00:00 hack-4.3.0-release/../escape",
    })
  ).toEqual({
    ok: false,
    reason: "unsafe archive path: hack-4.3.0-release/../escape",
  });

  expect(
    inspectTarArchiveEntries({
      rootName: "hack-4.3.0-release",
      namesText: "other-root/hack",
      detailsText: "-rwxr-xr-x 0/0 1 2026-01-01 00:00 other-root/hack",
    }).ok
  ).toBe(false);

  for (const kind of ["l", "h", "c"] as const) {
    const verdict = inspectTarArchiveEntries({
      rootName: "hack-4.3.0-release",
      namesText: "hack-4.3.0-release/link",
      detailsText: `${kind}rwxrwxrwx 0/0 0 2026-01-01 00:00 hack-4.3.0-release/link`,
    });
    expect(verdict).toEqual({
      ok: false,
      reason: `non-regular archive entry type "${kind}"`,
    });
  }
});

test("renderMockReleasePreloadScript enforces fail-closed GET/URL/preconnect rules with closed-enum diagnostics and scoped v4 WASM data-URI denial", () => {
  const v4Script = renderMockReleasePreloadScript({
    archiveName: STAGED_V5_ARCHIVE_NAME,
    tag: "v5.0.0",
    includeDigest: false,
    allowEmbeddedWasmDataUri: true,
  });
  expect(v4Script).toContain('throw new Error("expected GET")');
  expect(v4Script).toContain('throw new Error("unrecognized test request")');
  expect(v4Script).toContain('throw new Error("unexpected preconnect")');
  expect(v4Script).toContain('address === metadata && sKind === "none"');
  expect(v4Script).toContain(
    'address === url && sKind === "none" && process.env.QUALIFICATION_ARCHIVE'
  );
  expect(v4Script).toContain('"content-length": String(file.size)');
  expect(v4Script).toContain('"github-api-release"');
  expect(v4Script).toContain('"github-download"');
  expect(v4Script).toContain('"localhost-status"');
  expect(v4Script).toContain('"localhost-other"');
  expect(v4Script).toContain('"loopback-other"');
  expect(v4Script).toContain('"data-wasm"');
  expect(v4Script).toContain('"data-other"');
  expect(v4Script).toContain('"trial-daemon-sock"');
  expect(v4Script).toContain('"other-unix"');
  expect(v4Script).toContain("endpoint=preconnect,socket=none");
  expect(v4Script).toContain(
    'sKind === "none" && address.startsWith("data:application/octet-stream;base64,AGFzbQ")'
  );
  expect(v4Script).toContain('note("embedded-wasm-data-uri")');
  expect(v4Script).toContain(
    'throw new Error("embedded wasm data uri denied")'
  );
  expect(v4Script).not.toContain("QUALIFICATION_DIGEST");
  // No unproven daemon or URL allowances in the fail-closed seam.
  expect(v4Script).not.toContain("local-daemon-status");
  expect(v4Script).not.toContain("local daemon offline");
  // Never interpolate arbitrary URLs, methods, or socket paths into event logs.
  expect(v4Script).not.toContain("${address}");
  expect(v4Script).not.toContain("${method}");
  expect(v4Script).not.toContain("${unix");

  const v5Script = renderMockReleasePreloadScript({
    archiveName: STAGED_V5_ARCHIVE_NAME,
    tag: "v5.0.0",
    includeDigest: true,
  });
  expect(v5Script).toContain(
    'digest: "sha256:" + process.env.QUALIFICATION_DIGEST'
  );
  expect(v5Script).not.toContain("local-daemon-status");
  expect(v5Script).not.toContain("local daemon offline");
  expect(v5Script).not.toContain("embedded-wasm-data-uri");
  expect(v5Script).not.toContain("embedded wasm data uri denied");
});

test("summarizeSafeUnrecognizedEvents counts only validated closed-enum tokens and collapses arbitrary lines", () => {
  const summary = summarizeSafeUnrecognizedEvents([
    "ready",
    "metadata",
    "unrecognized:stage=check,method=GET,endpoint=localhost-status,socket=other-unix",
    "unrecognized:stage=apply,method=other,endpoint=preconnect,socket=none",
    "unrecognized:stage=check,method=GET,endpoint=localhost-status,socket=other-unix",
    "unrecognized:https://secret.example/token=abc123",
  ]);
  expect(summary).toBe(
    "unrecognized:invalid (x1); unrecognized:stage=apply,method=other,endpoint=preconnect,socket=none (x1); unrecognized:stage=check,method=GET,endpoint=localhost-status,socket=other-unix (x2)"
  );
  expect(summary).not.toContain("secret.example");
  expect(summary).not.toContain("abc123");
  expect(summarizeSafeUnrecognizedEvents(["ready", "metadata", "asset"])).toBe(
    ""
  );
});

test("verifyUpgradeCheckCompanionsReport validates blocker repair action and ok state", () => {
  const blockerPayload = JSON.stringify({
    ok: false,
    data: {
      machine: [
        {
          id: "install-companions",
          status: "blocker",
          args: ["update", "--repair"],
        },
      ],
    },
  });
  expect(
    verifyUpgradeCheckCompanionsReport({
      stdout: blockerPayload,
      expectedStatus: "blocker",
    }).ok
  ).toBe(true);

  const wrongArgsPayload = JSON.stringify({
    machine: [
      {
        id: "install-companions",
        status: "blocker",
        args: null,
      },
    ],
  });
  expect(
    verifyUpgradeCheckCompanionsReport({
      stdout: wrongArgsPayload,
      expectedStatus: "blocker",
    }).ok
  ).toBe(false);

  const okPayload = JSON.stringify({
    machine: [{ id: "install-companions", status: "ok" }],
  });
  expect(
    verifyUpgradeCheckCompanionsReport({
      stdout: okPayload,
      expectedStatus: "ok",
    }).ok
  ).toBe(true);

  expect(
    verifyUpgradeCheckCompanionsReport({
      stdout: "not-json",
      expectedStatus: "ok",
    }).ok
  ).toBe(false);
});

test("redactText strips ANSI escapes, replaces secrets longest-first, and matches short values as whole tokens", () => {
  const secrets = new Set(["1", "secret", "secret-longer-value"]);
  const raw =
    "\u001b[31msecret-longer-value\u001b[0m and secret; step 10 code 1\r\nline2";
  expect(redactText(raw, secrets)).toBe(
    "[REDACTED] and [REDACTED]; step 10 code [REDACTED]\nline2"
  );
});

test("createExclusivePrivateScratch requires a new leaf and never chmods or modifies existing targets or symlinks", async () => {
  const root = await mkdtemp(join(tmpdir(), "v4-qual-scratch-"));
  try {
    const fresh = join(root, "new-leaf");
    const identity = await createExclusivePrivateScratch(fresh);
    const info = await lstat(fresh);
    expect(info.isDirectory()).toBe(true);
    expect(info.isSymbolicLink()).toBe(false);
    expect(info.mode & 0o777).toBe(0o700);
    expect(identity.dev).toBe(info.dev);
    expect(identity.ino).toBe(info.ino);

    // Pre-existing empty dir: refused without changing its 0755 mode.
    const existingEmpty = join(root, "existing-empty");
    await mkdir(existingEmpty, { mode: 0o755 });
    await chmod(existingEmpty, 0o755);
    await expect(createExclusivePrivateScratch(existingEmpty)).rejects.toThrow(
      /already exists/
    );
    expect((await lstat(existingEmpty)).mode & 0o777).toBe(0o755);

    // Pre-existing non-empty dir: refused and contents untouched.
    const nonEmpty = join(root, "non-empty");
    const sentinel = join(nonEmpty, "keep.txt");
    await mkdir(nonEmpty, { mode: 0o755 });
    await chmod(nonEmpty, 0o755);
    await writeFile(sentinel, "do-not-delete");
    await expect(createExclusivePrivateScratch(nonEmpty)).rejects.toThrow(
      /already exists/
    );
    expect((await lstat(nonEmpty)).mode & 0o777).toBe(0o755);
    expect(await readFile(sentinel, "utf8")).toBe("do-not-delete");

    // Pre-existing regular file: refused and contents untouched.
    const filePath = join(root, "regular-file");
    await writeFile(filePath, "keep-file", { mode: 0o644 });
    await expect(createExclusivePrivateScratch(filePath)).rejects.toThrow(
      /already exists/
    );
    expect(await readFile(filePath, "utf8")).toBe("keep-file");

    // Pre-existing symlink to an outside user directory: refused without chmodding target.
    const outsideTarget = join(root, "outside-user-dir");
    const outsideFile = join(outsideTarget, "user-data.txt");
    await mkdir(outsideTarget, { mode: 0o755 });
    await chmod(outsideTarget, 0o755);
    await writeFile(outsideFile, "outside-precious");
    const dirLink = join(root, "dir-link");
    await symlink(outsideTarget, dirLink);
    await expect(createExclusivePrivateScratch(dirLink)).rejects.toThrow(
      /already exists/
    );
    expect((await lstat(outsideTarget)).mode & 0o777).toBe(0o755);
    expect(await readFile(outsideFile, "utf8")).toBe("outside-precious");

    // Pre-existing dangling symlink: refused cleanly.
    const danglingLink = join(root, "dangling-link");
    await symlink(join(root, "nonexistent-target"), danglingLink);
    await expect(createExclusivePrivateScratch(danglingLink)).rejects.toThrow(
      /already exists/
    );

    // Missing parent directory: refused without recursive mkdir.
    await expect(
      createExclusivePrivateScratch(join(root, "missing-parent", "leaf"))
    ).rejects.toThrow(/parent directory does not exist/);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("cleanupOwnedScratch verifies identity before removal and preserves swapped or outside targets", async () => {
  const root = await mkdtemp(join(tmpdir(), "v4-qual-clean-"));
  try {
    const scratch = join(root, "run-1");
    const identity = await createExclusivePrivateScratch(scratch);
    await mkdir(join(scratch, "staged-v5"), { mode: 0o700 });
    await writeFile(join(scratch, "staged-v5", "archive.tar.gz"), "bytes");
    await writeFile(join(scratch, "report.md"), "# report\n", { mode: 0o600 });

    expect(await cleanupOwnedScratch({ identity, keepReport: true })).toEqual({
      ok: true,
    });
    expect(await readFile(join(scratch, "report.md"), "utf8")).toBe(
      "# report\n"
    );
    expect(
      await lstat(join(scratch, "staged-v5")).catch(() => null)
    ).toBeNull();

    // Swap scratch with a symlink pointing to an outside user directory: cleanup MUST refuse.
    const outsideDir = join(root, "outside-user-data");
    const outsideFile = join(outsideDir, "important.txt");
    await mkdir(outsideDir, { mode: 0o700 });
    await writeFile(outsideFile, "preserve-me");
    const movedAway = join(root, "moved-away");
    await rename(scratch, movedAway);
    await symlink(outsideDir, scratch);

    const swappedResult = await cleanupOwnedScratch({
      identity,
      keepReport: true,
    });
    expect(swappedResult.ok).toBe(false);
    expect(await readFile(outsideFile, "utf8")).toBe("preserve-me");

    // Replace scratch with a different directory inode: cleanup MUST still refuse.
    await rm(scratch);
    const replacementFile = join(scratch, "keep-replacement.txt");
    await mkdir(scratch, { mode: 0o700 });
    await writeFile(replacementFile, "new-inode-data");
    const replacedResult = await cleanupOwnedScratch({
      identity,
      keepReport: true,
    });
    expect(replacedResult.ok).toBe(false);
    expect(await readFile(replacementFile, "utf8")).toBe("new-inode-data");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("classifyDockerListResult never classifies non-zero exit, signal, or timeout as zero leftovers", () => {
  expect(
    classifyDockerListResult({
      exit: 0,
      signal: null,
      killedAtLimitMs: null,
      stdout: "",
    })
  ).toEqual({ ok: true, items: [] });

  expect(
    classifyDockerListResult({
      exit: 0,
      signal: null,
      killedAtLimitMs: null,
      stdout: "cid-1\ncid-2\n",
    })
  ).toEqual({ ok: true, items: ["cid-1", "cid-2"] });

  // Non-zero exit with empty stdout MUST fail closed (unknown state, NOT 0 leftovers).
  expect(
    classifyDockerListResult({
      exit: 1,
      signal: null,
      killedAtLimitMs: null,
      stdout: "",
    })
  ).toEqual({ ok: false, reason: "exit 1" });

  expect(
    classifyDockerListResult({
      exit: null,
      signal: "SIGTERM",
      killedAtLimitMs: null,
      stdout: "",
    })
  ).toEqual({ ok: false, reason: "signal SIGTERM" });

  expect(
    classifyDockerListResult({
      exit: null,
      signal: "SIGKILL",
      killedAtLimitMs: 120_000,
      stdout: "",
    })
  ).toEqual({ ok: false, reason: "timed out at 120s" });
});

test("evaluateQualificationOutcome fails closed on incomplete versions, failed preflight, or empty steps", () => {
  const passStep = {
    step: "1 pass",
    command: "true",
    exit: 0,
    seconds: 0.1,
    result: "pass" as const,
    note: "ok",
  };

  expect(
    evaluateQualificationOutcome({
      steps: [passStep],
      requestedVersions: ["4.3.0", "4.3.1"],
      completedVersions: new Set(["4.3.0"]),
      passedPreflight: true,
    })
  ).toMatchObject({
    ok: false,
    missingVersions: ["4.3.1"],
  });

  expect(
    evaluateQualificationOutcome({
      steps: [passStep],
      requestedVersions: ["4.3.0"],
      completedVersions: new Set(["4.3.0"]),
      passedPreflight: false,
    }).ok
  ).toBe(false);

  expect(
    evaluateQualificationOutcome({
      steps: [],
      requestedVersions: ["4.3.0"],
      completedVersions: new Set(["4.3.0"]),
      passedPreflight: true,
    }).ok
  ).toBe(false);

  expect(
    evaluateQualificationOutcome({
      steps: [passStep],
      requestedVersions: ["4.3.0", "4.3.1"],
      completedVersions: new Set(["4.3.0", "4.3.1"]),
      passedPreflight: true,
    })
  ).toMatchObject({
    ok: true,
    failedSteps: 0,
    missingVersions: [],
  });
});

test("formatQualificationSummary never claims source-CLI repair ran when trials stopped early", () => {
  const earlyFail = formatQualificationSummary({
    outcome: {
      ok: false,
      failedSteps: 2,
      missingVersions: ["4.3.0", "4.3.1"],
      reason: "2 step(s) failed",
    },
    totalSteps: 32,
    requestedVersions: ["4.3.0", "4.3.1"],
    repairAttemptedVersions: new Set(),
    repairedVersions: new Set(),
  });
  expect(earlyFail).toContain("FAIL: 32 steps, 2 failed (2 step(s) failed).");
  expect(earlyFail).toContain(
    "Staged v5 source-CLI repair did not run (stopped before repair for 4.3.0, 4.3.1);"
  );
  expect(earlyFail).not.toContain("Staged v5 repair ran");

  const partialFail = formatQualificationSummary({
    outcome: {
      ok: false,
      failedSteps: 1,
      missingVersions: ["4.3.1"],
      reason: "1 step(s) failed",
    },
    totalSteps: 40,
    requestedVersions: ["4.3.0", "4.3.1"],
    repairAttemptedVersions: new Set(["4.3.0"]),
    repairedVersions: new Set(["4.3.0"]),
  });
  expect(partialFail).toContain(
    "Staged v5 source-CLI repair attempted for [4.3.0] (completed for [4.3.0], did not run for [4.3.1]);"
  );

  const allPassed = formatQualificationSummary({
    outcome: {
      ok: true,
      failedSteps: 0,
      missingVersions: [],
      reason: "all requested versions completed with zero failures",
    },
    totalSteps: 64,
    requestedVersions: ["4.3.0", "4.3.1"],
    repairAttemptedVersions: new Set(["4.3.0", "4.3.1"]),
    repairedVersions: new Set(["4.3.0", "4.3.1"]),
  });
  expect(allPassed).toContain("PASS: 64 steps, 0 failed");
  expect(allPassed).toContain(
    "Staged v5 repair ran via current-source CLI against local staged archive digest for 4.3.0, 4.3.1"
  );
});

test("preserveDistBinaries restores pre-existing dist binaries and removes newly created ones even on failure", async () => {
  const root = await mkdtemp(join(tmpdir(), "v4-qual-dist-"));
  try {
    const distDir = join(root, "dist");
    const backupDir = join(root, "backup");
    await mkdir(distDir, { mode: 0o755 });
    await writeFile(join(distDir, "hack"), "original-hack", { mode: 0o755 });
    await writeFile(
      join(distDir, "hack-config-compiler"),
      "original-compiler",
      { mode: 0o755 }
    );

    const outcome = await preserveDistBinaries({
      distDir,
      backupDir,
      fn: async () => {
        await writeFile(join(distDir, "hack"), "staged-5.0.0-hack");
        await writeFile(join(distDir, "hack-cli-compat"), "staged handler");
        await writeFile(
          join(distDir, "hack-config-compiler"),
          "staged-5.0.0-compiler"
        );
        await writeFile(
          join(distDir, "hack-lifecycle-supervisor"),
          "staged-5.0.0-supervisor"
        );
        return "built";
      },
    });
    expect(outcome).toEqual({
      result: "built",
      preserved: true,
      restoredCount: 2,
      removedCount: 2,
    });
    expect(await readFile(join(distDir, "hack"), "utf8")).toBe("original-hack");
    expect(
      await lstat(join(distDir, "hack-cli-compat")).catch(() => null)
    ).toBeNull();
    expect(await readFile(join(distDir, "hack-config-compiler"), "utf8")).toBe(
      "original-compiler"
    );
    expect(
      await lstat(join(distDir, "hack-lifecycle-supervisor")).catch(() => null)
    ).toBeNull();

    await expect(
      preserveDistBinaries({
        distDir,
        backupDir: join(root, "backup-err"),
        fn: async () => {
          await writeFile(join(distDir, "hack"), "mutated-before-throw");
          await writeFile(
            join(distDir, "hack-cli-compat"),
            "staged before error"
          );
          await writeFile(
            join(distDir, "hack-lifecycle-supervisor"),
            "temp-supervisor"
          );
          throw new Error("simulated build failure");
        },
      })
    ).rejects.toThrow(/simulated build failure/);
    expect(await readFile(join(distDir, "hack"), "utf8")).toBe("original-hack");
    expect(
      await lstat(join(distDir, "hack-cli-compat")).catch(() => null)
    ).toBeNull();
    expect(
      await lstat(join(distDir, "hack-lifecycle-supervisor")).catch(() => null)
    ).toBeNull();
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("existing linux-first-run.yml wires opt-in v4 upgrade step safely after first-run", async () => {
  const raw = await readFile(WORKFLOW_PATH, "utf8");
  const parsed = Bun.YAML.parse(raw);
  expect(isRecord(parsed)).toBe(true);
  if (!isRecord(parsed)) {
    return;
  }

  expect(parsed.permissions).toEqual({ contents: "read" });

  const onConfig = parsed.on;
  expect(isRecord(onConfig)).toBe(true);
  if (isRecord(onConfig)) {
    const pr = onConfig.pull_request;
    expect(isRecord(pr) && Array.isArray(pr.paths)).toBe(true);
    if (isRecord(pr) && Array.isArray(pr.paths)) {
      expect(pr.paths).toContain("scripts/linux-v4-upgrade-qualification.ts");
      expect(pr.paths).toContain(
        "tests/linux-v4-upgrade-qualification.test.ts"
      );
      expect(pr.paths).toContain("docs/qualification/v4-upgrade.md");
      expect(pr.paths).toContain("src/commands/update.ts");
      expect(pr.paths).toContain("src/lib/install-companions.ts");
    }

    const dispatch = onConfig.workflow_dispatch;
    expect(isRecord(dispatch) && isRecord(dispatch.inputs)).toBe(true);
    if (isRecord(dispatch) && isRecord(dispatch.inputs)) {
      expect(dispatch.inputs.v4_upgrade).toMatchObject({
        type: "boolean",
        required: false,
        default: false,
      });
    }
  }

  const jobs = parsed.jobs;
  expect(isRecord(jobs)).toBe(true);
  if (!isRecord(jobs)) {
    return;
  }
  // No new job may be added to the advisory workflow.
  expect(Object.keys(jobs)).toEqual(["first-run"]);

  const job = jobs["first-run"];
  expect(isRecord(job) && Array.isArray(job.steps)).toBe(true);
  if (!(isRecord(job) && Array.isArray(job.steps))) {
    return;
  }
  expect(job["timeout-minutes"]).toBe(35);

  const steps = job.steps.filter(isRecord);
  const checkout = steps.find(
    (step) =>
      typeof step.uses === "string" && step.uses.startsWith("actions/checkout@")
  );
  expect(checkout?.with).toMatchObject({
    "fetch-depth": 2,
    "persist-credentials": false,
  });

  const firstRunIdx = steps.findIndex(
    (step) => step.name === "Run Linux first-run check"
  );
  const firstRunReportIdx = steps.findIndex(
    (step) => step.name === "Retain first-run report"
  );
  const gateIdx = steps.findIndex((step) => step.id === "v4_upgrade_gate");
  const v4RunIdx = steps.findIndex(
    (step) => step.name === "Run Linux v4 -> v5 upgrade qualification (opt-in)"
  );
  const v4ReportIdx = steps.findIndex(
    (step) => step.name === "Retain Linux v4 upgrade qualification report"
  );

  expect(firstRunIdx).toBeGreaterThan(-1);
  expect(firstRunReportIdx).toBeGreaterThan(firstRunIdx);
  expect(gateIdx).toBeGreaterThan(firstRunReportIdx);
  expect(v4RunIdx).toBeGreaterThan(gateIdx);
  expect(v4ReportIdx).toBeGreaterThan(v4RunIdx);

  const gateStep = steps[gateIdx];
  expect(typeof gateStep?.run).toBe("string");
  if (typeof gateStep?.run === "string") {
    expect(gateStep.run).toContain("git rev-list --parents -n 1 HEAD");
    expect(gateStep.run).toContain("git diff --name-only --no-renames -z");
    expect(gateStep.run).not.toContain("${{");

    // Keep the workflow bash case arms in sync with V4_UPGRADE_QUALIFICATION_PATH_PATTERNS.
    const caseMatch = gateStep.run.match(
      /case "\$path" in\s*([\s\S]*?)\)\s*run_v4=true/
    );
    expect(caseMatch).not.toBeNull();
    const casePatterns = (caseMatch?.[1] ?? "")
      .replaceAll("\\\n", "\n")
      .split("|")
      .map((arm) => arm.trim())
      .filter(Boolean)
      .map(
        (glob) =>
          new RegExp(
            `^${glob.replace(/[.+?^${}()|[\]\\]/g, "\\$&").replaceAll("*", ".*")}$`
          )
      );
    expect(casePatterns.length).toBeGreaterThanOrEqual(17);

    const syncSamples = [
      "scripts/linux-v4-upgrade-qualification.ts",
      "tests/linux-v4-upgrade-qualification.test.ts",
      "docs/qualification/v4-upgrade.md",
      ".github/workflows/linux-first-run.yml",
      "src/commands/update.ts",
      "src/commands/upgrade.ts",
      "src/lib/self-update.ts",
      "src/lib/release-install.ts",
      "src/lib/release-staging.ts",
      "src/lib/install-companions.ts",
      "src/lib/upgrade-check-probes.ts",
      "scripts/build-release.ts",
      "scripts/build-rust-cli.ts",
      "packages/hack-cli/src/launcher.rs",
      "src/lib/cli-executable.ts",
      "scripts/build-config-compiler.ts",
      "scripts/build-lifecycle-supervisor.ts",
      "scripts/install.sh",
      "scripts/installer/channel.ts",
      "install.sh",
      "tests/v4-updater-compat.test.ts",
      "tests/upgrade-installer.test.ts",
      "README.md",
      "src/commands/ps.ts",
      "src/lib/global-status.ts",
      "docs/versions/v5/install.md",
      "tests/cli-help.test.ts",
    ];
    for (const sample of syncSamples) {
      const bashMatch = casePatterns.some((pattern) => pattern.test(sample));
      expect(bashMatch, `workflow case parity for ${sample}`).toBe(
        shouldRunV4UpgradeQualification([sample])
      );
    }
  }

  const v4RunStep = steps[v4RunIdx];
  expect(v4RunStep?.if).toBe(
    "${{ steps.v4_upgrade_gate.outputs.run == 'true' }}"
  );
  expect(v4RunStep?.["timeout-minutes"]).toBe(20);
  expect(typeof v4RunStep?.run).toBe("string");
  if (typeof v4RunStep?.run === "string") {
    expect(v4RunStep.run).toContain(
      "bun scripts/linux-v4-upgrade-qualification.ts"
    );
    expect(v4RunStep.run).toContain('--scratch "$RUNNER_TEMP/v4-upgrade"');
    expect(v4RunStep.run).not.toContain("--staged-out");
  }

  const v4ReportStep = steps[v4ReportIdx];
  expect(v4ReportStep?.if).toBe(
    "${{ always() && steps.v4_upgrade_gate.outputs.run == 'true' }}"
  );
  expect(v4ReportStep?.with).toMatchObject({
    name: "linux-v4-upgrade-qualification-report",
    path: "${{ runner.temp }}/v4-upgrade/report.md",
  });
});
