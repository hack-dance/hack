import { expect, test } from "bun:test";
import {
  rustCliBuildJobs,
  rustCliBuildTimeoutMs,
} from "../scripts/build-rust-cli.ts";
import { COMPILER_HOSTS } from "../scripts/ci-change-scope.ts";

/**
 * HACK-1978. The stable build smoke is not a separate workflow: every push to
 * `next` or `main` already builds the stable archive on each release host in
 * CI's `Config compiler (<host>)` jobs and runs
 * `scripts/check-release-config-compiler.ts` on it, which installs the archive
 * through the generated download scripts and runs the installed `hack`. These
 * tests keep that claim true: the hosts `release.yml` publishes from must stay
 * covered by the CI push matrix, with the same toolchain pins and the same
 * build and acceptance commands.
 */

/** Runner label of each `release.yml` build host and the archive target it produces. */
const RELEASE_HOST_TARGETS: Record<string, string> = {
  "ubuntu-latest": "linux/x64",
  "ubuntu-24.04-arm": "linux/arm64",
  "macos-15": "darwin/arm64",
  "macos-15-intel": "darwin/x64",
};

interface Step {
  readonly if?: string;
  readonly name?: string;
  readonly uses?: string;
  readonly run?: string;
  readonly with?: Record<string, unknown>;
}
interface Job {
  readonly "timeout-minutes"?: string;
  readonly permissions?: Record<string, string>;
  readonly strategy?: { readonly matrix?: { readonly include?: unknown } };
  readonly steps: readonly Step[];
}

async function job(workflow: string, name: string): Promise<Job> {
  const parsed = Bun.YAML.parse(
    await Bun.file(`.github/workflows/${workflow}`).text()
  ) as { jobs: Record<string, Job> };
  const found = parsed.jobs[name];
  if (found === undefined) {
    throw new Error(`${workflow} has no ${name} job`);
  }
  return found;
}

function pins(steps: readonly Step[]) {
  const bun = steps.find((step) => step.uses?.startsWith("oven-sh/setup-bun@"));
  const rust = steps.find((step) =>
    step.uses?.startsWith("dtolnay/rust-toolchain@")
  );
  return { bun: bun?.with?.["bun-version"], rust: rust?.uses };
}

function runs(steps: readonly Step[]): string {
  return steps.map((step) => step.run ?? "").join("\n");
}

test("every stable release build host is a CI push compiler host", async () => {
  const release = await job("release.yml", "build");
  const include = release.strategy?.matrix?.include;
  expect(Array.isArray(include)).toBe(true);
  const labels = (include as { os: string }[]).map((entry) => entry.os);
  // A new or renamed release runner must be added to the table above, and then to CI.
  const targets = labels.map((label) => RELEASE_HOST_TARGETS[label]);
  expect(targets).not.toContain(undefined);
  expect(new Set(targets).size).toBe(labels.length);
  const ci = COMPILER_HOSTS.map((host) => `${host.platform}/${host.arch}`);
  expect([...targets].sort()).toEqual([...ci].sort());
});

test("CI and the release build use the same pins, build and installed-archive acceptance", async () => {
  const release = await job("release.yml", "build");
  const ci = await job("ci.yml", "config-compiler");
  expect(pins(release.steps)).toEqual(pins(ci.steps));
  expect(pins(ci.steps)).toEqual({
    bun: expect.any(String),
    rust: expect.stringMatching(/^dtolnay\/rust-toolchain@\d+\.\d+\.\d+$/),
  });
  // CI builds without a version override, so its archive carries package.json's
  // version: the one a stable tag must equal (stableReleaseVersion).
  expect(runs(ci.steps)).toContain(
    "bun run build:release --skip-tests --out=dist/config-compiler-release\n"
  );
  expect(runs(ci.steps)).toContain(
    "bun scripts/check-release-config-compiler.ts dist/config-compiler-release\n"
  );
  expect(runs(release.steps)).toContain(
    'bun run build:release "--version=$RELEASE_VERSION" --skip-tests'
  );
  expect(runs(ci.steps)).toContain(
    "bun scripts/check-release-lifecycle-supervisor.ts dist/config-compiler-release\n"
  );
  // The release accepts the installed archive before it uploads anything.
  const names = release.steps.map((step) => step.run ?? step.name ?? "");
  const accepted = names.indexOf(
    "bun scripts/check-release-config-compiler.ts dist/release"
  );
  const uploaded = release.steps.findIndex((step) =>
    step.uses?.startsWith("actions/upload-artifact@")
  );
  expect(accepted).toBeGreaterThan(-1);
  expect(uploaded).toBeGreaterThan(accepted);
  const supervisorAccepted = names.indexOf(
    "bun scripts/check-release-lifecycle-supervisor.ts dist/release"
  );
  expect(supervisorAccepted).toBeGreaterThan(-1);
  expect(uploaded).toBeGreaterThan(supervisorAccepted);
  // The CI smoke cannot publish: its token is read-only.
  expect(ci.permissions).toEqual({ contents: "read" });
});

test("CI builds the Rust CLI on every core and other builds keep two jobs", async () => {
  expect(rustCliBuildJobs({})).toBe("2");
  expect(rustCliBuildJobs({ CARGO_BUILD_JOBS: "" })).toBe("2");
  expect(rustCliBuildJobs({ CARGO_BUILD_JOBS: "default" })).toBe("default");
  const workflow = Bun.YAML.parse(
    await Bun.file(".github/workflows/ci.yml").text()
  ) as { env?: Record<string, string> };
  expect(workflow.env?.CARGO_BUILD_JOBS).toBe("default");
  const { steps } = await job("ci.yml", "config-compiler");
  // An explicit --jobs would silently override the workflow setting.
  expect(runs(steps)).not.toContain("--jobs");
  // The contracts still test the shipped release profile.
  expect(runs(steps)).toContain(
    "cargo test --locked --release --manifest-path packages/hack-cli/Cargo.toml"
  );
});

test("jobs install Zig before compiling the CLI and its guest helpers", async () => {
  for (const [workflow, name] of [
    ["ci.yml", "config-compiler"],
    ["ci.yml", "build-smoke"],
    ["ci.yml", "docker-e2e-shard"],
    ["ci.yml", "compose-upgrade-trial"],
    ["ci.yml", "resource-e2e"],
    ["linux-first-run.yml", "first-run"],
    ["release-rehearsal.yml", "build"],
    ["release.yml", "build"],
  ] as const) {
    const { steps } = await job(workflow, name);
    const commands = runs(steps);
    const setup = commands.indexOf("bash scripts/setup-cli-zig.sh");
    expect(setup).toBeGreaterThanOrEqual(0);
    expect(
      commands.search(/bun run build(?:\s|:release)|cargo clippy/)
    ).toBeGreaterThan(setup);
    if (name === "build") {
      // Both Intel and Apple Silicon need Zig in the CLI build step.
      for (const [os, script] of [
        ["Linux", "setup-linux-release.sh"],
        ["macOS", "setup-cli-zig.sh"],
      ]) {
        const install = steps.find(
          (step) => step.run === `bash scripts/${script}`
        );
        expect(install?.if).toBe(`runner.os == '${os}'`);
      }
    }
  }
});

test("the rehearsal qualifies all publishing hosts and keeps evidence without release access", async () => {
  const workflow = Bun.YAML.parse(
    await Bun.file(".github/workflows/release-rehearsal.yml").text()
  ) as {
    on: { pull_request: { paths: string[] } };
    permissions: Record<string, string>;
    jobs: Record<string, Job>;
  };
  expect(workflow.on.pull_request.paths).toContain("scripts/build-release.ts");
  expect(workflow.on.pull_request.paths).toContain("scripts/build-rust-cli.ts");
  expect(workflow.on.pull_request.paths).toContain("scripts/setup-cli-zig.sh");
  expect(workflow.on.pull_request.paths).toContain(
    "scripts/setup-linux-release.sh"
  );
  expect(workflow.on.pull_request.paths).toContain("scripts/zig-linux-cc");
  expect(workflow.on.pull_request.paths).toContain(
    "scripts/update-homebrew-tap.ts"
  );
  const rehearsal = await job("release-rehearsal.yml", "build");
  const release = await job("release.yml", "build");
  const include = rehearsal.strategy?.matrix?.include as readonly {
    job_minutes: number;
    os: string;
    target: string;
  }[];
  const releaseHosts = release.strategy?.matrix?.include as readonly {
    os: string;
  }[];
  expect(include.map((entry) => entry.os).sort()).toEqual(
    releaseHosts.map((entry) => entry.os).sort()
  );
  expect(rehearsal["timeout-minutes"]).toBe("${{ matrix.job_minutes }}");
  const expectedMinutes: Record<string, number> = {
    "darwin-arm64": 30,
    "darwin-x86_64": 45,
    "linux-arm64": 15,
    "linux-x86_64": 15,
  };
  for (const { os, target, job_minutes: jobMinutes } of include) {
    const platform = target.startsWith("darwin-") ? "darwin" : "linux";
    const arch = target.endsWith("-x86_64") ? "x64" : "arm64";
    const buildMinutes = rustCliBuildTimeoutMs(platform, arch) / 60_000;
    const limit = expectedMinutes[target];
    if (limit === undefined) {
      throw new Error(`Missing build budget for ${target}`);
    }
    expect(buildMinutes).toBe(limit);
    expect(jobMinutes).toBeGreaterThanOrEqual(buildMinutes + 15);
    expect(target).toBe(
      RELEASE_HOST_TARGETS[os]?.replace("/", "-").replace("-x64", "-x86_64") ??
        ""
    );
  }
  expect(pins(rehearsal.steps)).toEqual(pins(release.steps));
  expect(workflow.permissions).toEqual({ contents: "read" });
  expect(Object.keys(workflow.jobs)).toEqual(["build"]);
  expect(rehearsal.permissions).toBeUndefined();
  expect(rehearsal.steps[0]?.with?.["persist-credentials"]).toBe(false);
  const commands = runs(rehearsal.steps);
  expect(commands).toContain(
    'bun run build:release "--version=$RELEASE_VERSION" --skip-tests'
  );
  expect(commands).toContain(
    "bun scripts/check-release-config-compiler.ts dist/release"
  );
  expect(commands).toContain(
    "bun scripts/check-release-lifecycle-supervisor.ts dist/release"
  );
  expect(commands).not.toContain("gh release");
  const [packages, inventory, diagnostics, failed] = rehearsal.steps.slice(-4);
  // A PR retry can succeed without uploading another archive. Keep its
  // inventory separate from any earlier attempt's diagnostic files.
  const attempt = "${{ matrix.target }}-attempt-${{ github.run_attempt }}";
  for (const upload of [packages, inventory, failed]) {
    expect(upload?.uses).toBe("actions/upload-artifact@v4");
    expect(upload?.with?.overwrite).toBeUndefined();
  }
  expect(packages?.if).toBe("github.event_name == 'workflow_dispatch'");
  expect(packages?.with?.name).toBe(`stable-package-${attempt}`);
  expect(packages?.with?.["if-no-files-found"]).toBe("error");
  expect(packages?.with?.["retention-days"]).toBe(7);
  expect(packages?.with?.path).toBe(
    "dist/release/hack-*.tar.gz\ndist/release/hack-*install.sh\n"
  );
  expect(inventory?.with?.name).toBe(`stable-package-inventory-${attempt}`);
  expect(inventory?.with?.["retention-days"]).toBe(7);
  expect(diagnostics?.if).toBe("${{ failure() && !cancelled() }}");
  expect(diagnostics?.run).toContain("shasum -a 256");
  expect(failed?.if).toBe(diagnostics?.if);
  expect(failed?.with?.name).toBe(`stable-package-diagnostic-${attempt}`);
  expect(failed?.with?.["retention-days"]).toBe(3);
  expect(failed?.with?.path).toBe(
    `${packages?.with?.path}dist/release/diagnostic-sha256.txt\n`
  );
  expect(inventory?.if).toBeUndefined();
  expect(inventory?.with?.path).toBe(
    [
      "dist/release/package-files.txt",
      "dist/release/package-sha256.txt",
      "dist/release/source-revision.txt",
      "",
    ].join("\n")
  );
});
