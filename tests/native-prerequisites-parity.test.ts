import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { HACK_VERSION } from "../src/lib/hack-version.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

// HACK-2854: a native-format project checks tools, requires and
// min_cli_version before up/restart/run at the same point, with the same
// codes and messages, as the legacy file did.
// Each case spawns the CLI several times.
const CLI_TEST_TIMEOUT_MS = 240_000;
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

const SETTINGS = {
  min_cli_version: HACK_VERSION,
  tools: {
    "cloud-cli": {
      bins: ["unavailable-fixture-cloud"],
      install: "Install the example cloud CLI.",
    },
  },
  requires: {
    cloud: { check: ["true"], login: ["true"], tools: ["cloud-cli"] },
  },
};

type Format = "legacy" | "hack.config.json" | "hack.project.json";

async function project(
  format: Format,
  settings: Record<string, unknown> = SETTINGS
): Promise<string> {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-prereq-")));
  roots.push(root);
  await mkdir(join(root, ".hack"), { mode: 0o755 });
  if (format === "legacy") {
    await writeFile(
      join(root, ".hack/docker-compose.yml"),
      "services:\n  web:\n    image: acme/web:1\n"
    );
    await writeFile(
      join(root, ".hack/hack.config.json"),
      JSON.stringify({ name: "acme-web", ...settings })
    );
  } else {
    await writeFile(
      join(root, ".hack", format),
      JSON.stringify({
        schema_version: 1,
        name: "acme-web",
        ...settings,
        services: { web: { image: `sha256:${"a".repeat(64)}` } },
      })
    );
  }
  return root;
}

function run(
  root: string,
  argv: readonly string[],
  opts: { readonly cwd?: string } = {}
) {
  const cli = resolve(import.meta.dir, "../index.ts");
  const result = spawnSyncBounded([process.execPath, cli, ...argv], {
    cwd: opts.cwd ?? root,
    timeout: 60_000,
    env: privateCliEnv({
      root,
      env: {
        HACK_NO_INTERACTIVE: "1",
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
        HACK_RUNTIME_BACKEND: "compose",
      },
    }),
  });
  return {
    exit: result.exitCode,
    stdout: result.stdout.toString(),
    stderr: result.stderr.toString(),
  };
}

test(
  "an undeclared tool reference refuses up, restart and run identically in both formats",
  async () => {
    // Legacy parses tools/requires before start; a broken declaration refuses
    // with the parser's own code and message.
    const broken = {
      ...SETTINGS,
      requires: {
        cloud: { check: ["true"], login: ["true"], tools: ["missing-tool"] },
      },
    };
    const legacy = await project("legacy", broken);
    for (const format of ["hack.config.json", "hack.project.json"] as const) {
      const native = await project(format, broken);
      for (const argv of [
        ["up", "--json"],
        ["restart", "--json"],
      ]) {
        const before = run(legacy, argv);
        const after = run(native, argv);
        expect(before.exit).toBe(1);
        expect(after.exit).toBe(1);
        const expected = JSON.parse(before.stdout);
        expect(expected).toMatchObject({
          ok: false,
          error: { code: "E_UNKNOWN_HOST_TOOL" },
        });
        expect(JSON.parse(after.stdout)).toEqual(expected);
      }
      const before = run(legacy, ["run", "web"]);
      const after = run(native, ["run", "web"]);
      expect(before.exit).toBe(1);
      expect(after.exit).toBe(1);
      expect(before.stderr).toContain("E_UNKNOWN_HOST_TOOL");
      expect({ stdout: after.stdout, stderr: after.stderr }).toEqual({
        stdout: before.stdout,
        stderr: before.stderr,
      });
      // Selecting the project by --path from elsewhere takes the same check.
      const outside = await realpath(
        await mkdtemp(join(tmpdir(), "hack-cwd-"))
      );
      roots.push(outside);
      const byPath = run(native, ["up", "--json", "--path", native], {
        cwd: outside,
      });
      expect(byPath.exit).toBe(1);
      expect(JSON.parse(byPath.stdout)).toEqual(
        JSON.parse(run(legacy, ["up", "--json"]).stdout)
      );
    }
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "usage errors come first, then the refusal, before any other native output",
  async () => {
    const native = await project("hack.project.json", {
      ...SETTINGS,
      min_cli_version: "999.0.0",
      localDirectories: ["node_modules"],
    });
    const result = run(native, ["up", "--json"]);
    expect(result.exit).toBe(1);
    // No localDirectories warning ahead of the refusal.
    expect(result.stderr).toBe("");
    expect(JSON.parse(result.stdout)).toMatchObject({
      error: { code: "E_CLI_VERSION_TOO_OLD" },
    });
    // A usage error still wins over prerequisites, as in legacy.
    const usage = run(native, ["up", "--wait"]);
    expect(usage.exit).toBe(1);
    expect(usage.stderr).not.toContain("E_CLI_VERSION_TOO_OLD");
    expect(usage.stderr).toContain("hack up --help");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "restart --wait on Compose is the same usage error in both formats",
  async () => {
    const legacy = await project("legacy", {
      ...SETTINGS,
      min_cli_version: "999.0.0",
    });
    const before = run(legacy, ["restart", "--wait", "--json"]);
    expect(JSON.parse(before.stdout)).toMatchObject({
      error: { code: "E_USAGE" },
    });
    for (const format of ["hack.config.json", "hack.project.json"] as const) {
      const native = await project(format, {
        ...SETTINGS,
        min_cli_version: "999.0.0",
      });
      const after = run(native, ["restart", "--wait", "--json"]);
      expect(after.exit).toBe(before.exit);
      expect(JSON.parse(after.stdout)).toEqual(JSON.parse(before.stdout));
    }
    // Project selection still comes first: an unregistered --project is
    // reported as such, not as the --wait usage error.
    const missing = run(legacy, [
      "restart",
      "--wait",
      "--json",
      "--project",
      "missing-project",
    ]);
    expect(missing.exit).toBe(1);
    expect(JSON.parse(missing.stdout)).toMatchObject({
      error: { code: "E_PROJECT_NOT_FOUND" },
    });
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "without remotes, a missing tool does not stop up in either format (legacy checks requires per remote)",
  async () => {
    // Legacy enforces requires only for selected remote targets; native has no
    // remotes, so neither format refuses up for the missing tool itself.
    for (const format of [
      "legacy",
      "hack.config.json",
      "hack.project.json",
    ] as const) {
      // The same fixture with a newer min_cli_version refuses at the check, so
      // up reaches it; valid declarations then change nothing: up ends exactly
      // as for the same project without them, on stdout and stderr.
      const gate = run(
        await project(format, { ...SETTINGS, min_cli_version: "999.0.0" }),
        ["up", "--json"]
      );
      expect(JSON.parse(gate.stdout)).toMatchObject({
        error: { code: "E_CLI_VERSION_TOO_OLD" },
      });
      const withSettings = run(await project(format), ["up", "--json"]);
      const without = run(await project(format, {}), ["up", "--json"]);
      const normal = (text: string) =>
        text.replaceAll(/hack-prereq-\w+/g, "ROOT");
      expect(withSettings.exit).toBe(without.exit);
      expect({
        stdout: normal(withSettings.stdout),
        stderr: normal(withSettings.stderr),
      }).toEqual({
        stdout: normal(without.stdout),
        stderr: normal(without.stderr),
      });
      expect(withSettings.stdout).not.toContain("E_CLI_VERSION_TOO_OLD");
    }
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "a newer min_cli_version refuses a native project with the legacy message",
  async () => {
    const legacy = await project("legacy");
    const native = await project("hack.project.json");
    for (const root of [legacy, native]) {
      const file = join(
        root,
        ".hack",
        root === legacy ? "hack.config.json" : "hack.project.json"
      );
      const document = JSON.parse(await Bun.file(file).text());
      document.min_cli_version = "999.0.0";
      await writeFile(file, JSON.stringify(document));
    }
    const before = run(legacy, ["up", "--json"]);
    const after = run(native, ["up", "--json"]);
    expect(before.exit).toBe(1);
    expect(after.exit).toBe(1);
    expect(JSON.parse(after.stdout)).toEqual(JSON.parse(before.stdout));
    expect(after.stdout).toContain("999.0.0");
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "an unreadable native file is refused as invalid config, not an unexpected error",
  async () => {
    const root = await realpath(await mkdtemp(join(tmpdir(), "hack-prereq-")));
    roots.push(root);
    await mkdir(join(root, ".hack/hack.project.json"), {
      recursive: true,
      mode: 0o755,
    });
    const result = run(root, ["up", "--json"]);
    expect(result.exit).toBe(1);
    expect(JSON.parse(result.stdout)).toMatchObject({
      ok: false,
      error: { code: "E_CONFIG_INVALID" },
    });
  },
  CLI_TEST_TIMEOUT_MS
);
