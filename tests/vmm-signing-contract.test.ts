import { describe, expect, test } from "bun:test";
import { existsSync } from "node:fs";
import { chmod, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const repoRoot = resolve(import.meta.dir, "..");
const PLIST_BUDDY_PATH = "/usr/libexec/PlistBuddy";

async function writeStub(
  dir: string,
  name: string,
  body: string
): Promise<void> {
  const target = join(dir, name);
  await writeFile(target, body, "utf8");
  await chmod(target, 0o755);
}

async function createSigningFixture(opts: {
  readonly layout: "stable" | "prerelease";
  readonly withVmm: boolean;
  readonly leakHypervisorOnNative?: boolean;
}) {
  const root = await mkdtemp(join(tmpdir(), "hack-vmm-sign-test-"));
  const release = join(root, "release");
  const stubBin = join(root, "stub-bin");
  const logFile = join(root, "codesign.log");
  await mkdir(join(release, "assets/native"), { recursive: true });
  await mkdir(stubBin, { recursive: true });

  const cliName = opts.layout === "stable" ? "hack" : "hack-cli";
  const nativeName =
    opts.layout === "stable" ? "assets/native/hack-native" : "hack-native";
  await writeFile(join(release, cliName), "fake-cli-bytes\n");
  await writeFile(join(release, nativeName), "fake-native-bytes\n");
  await writeFile(
    join(release, "hack-config-compiler"),
    "fake-compiler-bytes\n"
  );
  await writeFile(
    join(release, "hack-lifecycle-supervisor"),
    "fake-supervisor-bytes\n"
  );
  if (opts.withVmm) {
    await writeFile(
      join(release, "assets/native/hack-vmm"),
      "fake-vmm-bytes\n"
    );
  }

  const teamId = "TEAM123456";
  const certHash = "0123456789ABCDEF0123456789ABCDEF01234567";

  await writeStub(
    stubBin,
    "security",
    `#!/bin/sh
if [ "$1" = "find-identity" ]; then
  printf '  1) ${certHash} "Developer ID Application: Hack Test (${teamId})"\\n'
fi
exit 0
`
  );

  await writeStub(
    stubBin,
    "codesign",
    `#!/bin/sh
printf '%s\\n' "$*" >> "${logFile}"
if [ "$1" = "--display" ]; then
  target=""
  for arg in "$@"; do
    target="$arg"
  done
  case "$target" in
    */hack-vmm)
      cat "${join(repoRoot, "scripts/vmm.entitlements")}"
      ;;
    */hack|*/hack-cli)
      cat "${join(repoRoot, "scripts/cli.entitlements")}"
      ;;
    */hack-native)
      if [ "${opts.leakHypervisorOnNative ? "1" : "0"}" = "1" ]; then
        cat "${join(repoRoot, "scripts/vmm.entitlements")}"
      fi
      ;;
  esac
fi
exit 0
`
  );

  await writeStub(
    stubBin,
    "ditto",
    `#!/bin/sh
out=""
for arg in "$@"; do
  out="$arg"
done
printf 'stub-zip\\n' > "$out"
exit 0
`
  );

  await writeStub(
    stubBin,
    "xcrun",
    `#!/bin/sh
printf '{"status":"Accepted","id":"stub-submission-1"}\\n'
exit 0
`
  );

  await writeStub(
    stubBin,
    "plutil",
    `#!/bin/sh
if [ "$2" = "status" ]; then
  printf 'Accepted\\n'
elif [ "$2" = "id" ]; then
  printf 'stub-submission-1\\n'
fi
exit 0
`
  );

  await writeStub(
    stubBin,
    "base64",
    `#!/bin/sh
printf 'stub-p12-bytes'
exit 0
`
  );

  return { root, release, stubBin, logFile, teamId };
}

describe("macOS hack-vmm signing, entitlements, and candidate staging contract", () => {
  test("scripts/vmm.entitlements carries hypervisor + disable-library-validation while cli.entitlements stays hypervisor-free", async () => {
    const vmmPlist = await Bun.file(
      join(repoRoot, "scripts/vmm.entitlements")
    ).text();
    const cliPlist = await Bun.file(
      join(repoRoot, "scripts/cli.entitlements")
    ).text();

    expect(vmmPlist).toContain("<key>com.apple.security.hypervisor</key>");
    expect(vmmPlist).toContain(
      "<key>com.apple.security.cs.disable-library-validation</key>"
    );
    expect(vmmPlist).not.toContain(
      "com.apple.security.cs.allow-unsigned-executable-memory"
    );
    expect(cliPlist).not.toContain("com.apple.security.hypervisor");

    if (existsSync("/usr/bin/plutil")) {
      const lint = Bun.spawnSync(
        [
          "/usr/bin/plutil",
          "-lint",
          join(repoRoot, "scripts/vmm.entitlements"),
        ],
        { stdout: "pipe", stderr: "pipe" }
      );
      expect(lint.exitCode).toBe(0);
    }
  });

  test("signing and candidate build scripts pass shell syntax validation", () => {
    const signSyntax = Bun.spawnSync(
      ["bash", "-n", join(repoRoot, "scripts/sign-stable-native.sh")],
      { stdout: "pipe", stderr: "pipe" }
    );
    expect(signSyntax.stderr.toString()).toBe("");
    expect(signSyntax.exitCode).toBe(0);

    const buildSyntax = Bun.spawnSync(
      ["sh", "-n", join(repoRoot, "scripts/build-native-candidate.sh")],
      { stdout: "pipe", stderr: "pipe" }
    );
    expect(buildSyntax.stderr.toString()).toBe("");
    expect(buildSyntax.exitCode).toBe(0);
  });

  test("prerelease.yml wires optional hack-vmm Developer-ID signing cleanly without inline expressions in run", async () => {
    const workflowText = await Bun.file(
      join(repoRoot, ".github/workflows/prerelease.yml")
    ).text();
    const workflow = Bun.YAML.parse(workflowText) as {
      jobs: {
        build: {
          steps: Array<{
            name?: string;
            env?: Record<string, string>;
            run?: string;
          }>;
        };
      };
    };

    const signStep = workflow.jobs.build.steps.find((step) =>
      step.run?.includes("scripts/sign-stable-native.sh")
    );
    expect(signStep).toBeDefined();
    expect(signStep?.run).toContain(
      '"$HACK_PRERELEASE_BUNDLE/assets/native/hack-vmm"'
    );
    expect(signStep?.run).not.toContain("${{");
    expect(signStep?.env?.APPLE_CERTIFICATE_P12).toBe(
      "${{ secrets.APPLE_CERTIFICATE_P12 }}"
    );
    expect(signStep?.env?.APPLE_TEAM_ID).toBe("${{ secrets.APPLE_TEAM_ID }}");
  });

  test("build-native-candidate.sh keeps hack-vmm opt-in via --with-vmm / HACK_CANDIDATE_WITH_VMM", async () => {
    const script = await Bun.file(
      join(repoRoot, "scripts/build-native-candidate.sh")
    ).text();
    expect(script).toContain("with_vmm=false");
    expect(script).toContain("--with-vmm");
    expect(script).toContain("HACK_CANDIDATE_WITH_VMM");
    expect(script).toContain("packages/hack-vmm/Cargo.toml");
    expect(script).toContain("packages/hack-vm-agent/Cargo.toml");
    expect(script).toContain("scripts/vmm.entitlements");
    expect(script).toContain("assets/native/hack-vmm");
    expect(script).toContain("assets/native/hack-vm-agent");
  });

  for (const scenario of [
    {
      name: "stable layout with optional hack-vmm staged",
      layout: "stable" as const,
      withVmm: true,
    },
    {
      name: "stable layout without hack-vmm staged",
      layout: "stable" as const,
      withVmm: false,
    },
    {
      name: "prerelease layout with optional hack-vmm staged",
      layout: "prerelease" as const,
      withVmm: true,
    },
  ]) {
    test(`sign-stable-native.sh signs and notarizes ${scenario.name}`, async () => {
      if (!existsSync(PLIST_BUDDY_PATH)) {
        return;
      }

      const fixture = await createSigningFixture(scenario);
      try {
        const result = Bun.spawnSync(
          [
            "bash",
            join(repoRoot, "scripts/sign-stable-native.sh"),
            fixture.release,
          ],
          {
            env: {
              ...process.env,
              PATH: `${fixture.stubBin}:${process.env.PATH ?? "/usr/bin:/bin"}`,
              APPLE_CERTIFICATE_P12: "c3R1Yg==",
              APPLE_CERTIFICATE_PASSWORD: "stub-password",
              APPLE_ID: "stub@example.com",
              APPLE_ID_PASSWORD: "stub-app-password",
              APPLE_TEAM_ID: fixture.teamId,
            },
            stdout: "pipe",
            stderr: "pipe",
          }
        );

        expect(result.stderr.toString()).toBe("");
        expect(result.exitCode).toBe(0);

        const codesignLog = await Bun.file(fixture.logFile).text();
        const shaFile = await Bun.file(
          join(fixture.release, "notarized-binaries.sha256")
        ).text();

        expect(codesignLog).toContain(
          `--entitlements ${join(repoRoot, "scripts/cli.entitlements")}`
        );
        if (scenario.withVmm) {
          expect(codesignLog).toContain(
            `--entitlements ${join(repoRoot, "scripts/vmm.entitlements")} ${join(fixture.release, "assets/native/hack-vmm")}`
          );
          expect(shaFile).toContain("  assets/native/hack-vmm\n");
        } else {
          expect(codesignLog).not.toContain("vmm.entitlements");
          expect(shaFile).not.toContain("hack-vmm");
        }

        const verifySha = Bun.spawnSync(
          ["shasum", "-a", "256", "--check", "notarized-binaries.sha256"],
          { cwd: fixture.release, stdout: "pipe", stderr: "pipe" }
        );
        expect(verifySha.exitCode).toBe(0);
      } finally {
        await rm(fixture.root, { recursive: true, force: true });
      }
    }, 15_000);
  }

  test("sign-stable-native.sh refuses if hack-native ever carries the hypervisor entitlement", async () => {
    if (!existsSync(PLIST_BUDDY_PATH)) {
      return;
    }

    const leaked = await createSigningFixture({
      layout: "stable",
      withVmm: true,
      leakHypervisorOnNative: true,
    });
    try {
      const result = Bun.spawnSync(
        [
          "bash",
          join(repoRoot, "scripts/sign-stable-native.sh"),
          leaked.release,
        ],
        {
          env: {
            ...process.env,
            PATH: `${leaked.stubBin}:${process.env.PATH ?? "/usr/bin:/bin"}`,
            APPLE_CERTIFICATE_P12: "c3R1Yg==",
            APPLE_CERTIFICATE_PASSWORD: "stub-password",
            APPLE_ID: "stub@example.com",
            APPLE_ID_PASSWORD: "stub-app-password",
            APPLE_TEAM_ID: leaked.teamId,
          },
          stdout: "pipe",
          stderr: "pipe",
        }
      );
      expect(result.exitCode).not.toBe(0);
      expect(result.stderr.toString()).toContain(
        "Unexpected hypervisor entitlement"
      );
    } finally {
      await rm(leaked.root, { recursive: true, force: true });
    }
  }, 15_000);
});
