import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { resolve } from "node:path";

import {
  inspectTarArchiveEntries,
  OFFICIAL_LINUX_V4_PINS,
  parseQualificationArgs,
  redactText,
  renderMockReleasePreloadScript,
  STAGED_V5_ARCHIVE_NAME,
  STAGED_V5_VERSION,
  shouldRunV4UpgradeQualification,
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

test("parseQualificationArgs validates flags, absolute paths, and exclusivity", () => {
  expect(parseQualificationArgs(["--scratch", "/tmp/v4-qual"])).toEqual({
    scratch: "/tmp/v4-qual",
    stagedOut: null,
    stagedDir: null,
    cacheDir: null,
    versions: ["4.3.0", "4.3.1"],
    keep: false,
  });

  expect(
    parseQualificationArgs([
      "--scratch",
      "/tmp/v4-qual",
      "--staged-out",
      "/tmp/v4-stage",
      "--cache-dir",
      "/tmp/v4-cache",
      "--versions",
      "4.3.1,4.3.1",
      "--keep",
    ])
  ).toEqual({
    scratch: "/tmp/v4-qual",
    stagedOut: "/tmp/v4-stage",
    stagedDir: null,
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
      "--staged-dir",
      "/tmp/b",
    ])
  ).toThrow(/not both/);
  expect(() =>
    parseQualificationArgs([
      "--scratch",
      "/tmp/v4-qual",
      "--staged-out",
      "relative/stage",
    ])
  ).toThrow(/--staged-out must be/);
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

test("renderMockReleasePreloadScript enforces fail-closed GET/URL/preconnect rules and optional digest", () => {
  const v4Script = renderMockReleasePreloadScript({
    archiveName: STAGED_V5_ARCHIVE_NAME,
    tag: "v5.0.0",
    includeDigest: false,
  });
  expect(v4Script).toContain('throw new Error("expected GET")');
  expect(v4Script).toContain('throw new Error("unrecognized test request")');
  expect(v4Script).toContain('throw new Error("unexpected preconnect")');
  expect(v4Script).toContain('"content-length": String(file.size)');
  expect(v4Script).not.toContain("QUALIFICATION_DIGEST");

  const v5Script = renderMockReleasePreloadScript({
    archiveName: STAGED_V5_ARCHIVE_NAME,
    tag: "v5.0.0",
    includeDigest: true,
  });
  expect(v5Script).toContain(
    'digest: "sha256:" + process.env.QUALIFICATION_DIGEST'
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

test("redactText strips ANSI escapes and replaces secrets longest-first", () => {
  const secrets = new Set(["secret", "secret-longer-value"]);
  const raw = "\u001b[31msecret-longer-value\u001b[0m and secret\r\nline2";
  expect(redactText(raw, secrets)).toBe("[REDACTED] and [REDACTED]\nline2");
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
  }

  const v4RunStep = steps[v4RunIdx];
  expect(v4RunStep?.if).toBe(
    "${{ steps.v4_upgrade_gate.outputs.run == 'true' }}"
  );
  expect(typeof v4RunStep?.run).toBe("string");
  if (typeof v4RunStep?.run === "string") {
    expect(v4RunStep.run).toContain(
      "bun scripts/linux-v4-upgrade-qualification.ts"
    );
    expect(v4RunStep.run).toContain(
      '--staged-out "$RUNNER_TEMP/v4-upgrade-stage"'
    );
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
