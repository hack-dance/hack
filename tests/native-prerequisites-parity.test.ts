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

function run(root: string, argv: readonly string[]) {
  const cli = resolve(import.meta.dir, "../index.ts");
  const result = spawnSyncBounded([process.execPath, cli, ...argv], {
    cwd: root,
    timeout: 60_000,
    env: privateCliEnv({
      root,
      env: {
        HACK_NO_INTERACTIVE: "1",
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
      },
    }),
  });
  return {
    exit: result.exitCode,
    stdout: result.stdout.toString(),
    stderr: result.stderr.toString(),
  };
}

test("an undeclared tool reference refuses up, restart and run identically in both formats", async () => {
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
    expect(before.stderr + before.stdout).toContain("E_UNKNOWN_HOST_TOOL");
    expect(after.stderr + after.stdout).toContain("E_UNKNOWN_HOST_TOOL");
  }
});

test("without remotes, a missing tool does not stop up in either format (legacy checks requires per remote)", async () => {
  // Legacy enforces requires only for selected remote targets; native has no
  // remotes, so neither format refuses up for the missing tool itself.
  for (const format of [
    "legacy",
    "hack.config.json",
    "hack.project.json",
  ] as const) {
    const root = await project(format);
    const result = run(root, ["up", "--json"]);
    expect(result.stdout + result.stderr).not.toContain(
      "E_PREREQUISITE_TOOL_MISSING"
    );
  }
});

test("a newer min_cli_version refuses a native project with the legacy message", async () => {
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
});
