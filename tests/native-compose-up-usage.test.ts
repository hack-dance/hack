import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { UP_WAIT_ON_COMPOSE_REFUSAL } from "../src/lib/native-compose-option-refusal.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

// The option checks of a native-format project on the Compose backend, through
// the CLI. `min_cli_version` is unreachable, so a command line that passes the
// option checks stops at E_CLI_VERSION_TOO_OLD before any engine work, and a
// usage error must come ahead of that refusal.
// Each case spawns the CLI several times.
const CLI_TEST_TIMEOUT_MS = 240_000;
const TOO_OLD = "E_CLI_VERSION_TOO_OLD";
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

type Format = "legacy" | "hack.config.json";

async function project(format: Format): Promise<string> {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-usage-")));
  roots.push(root);
  await mkdir(join(root, ".hack"), { mode: 0o755 });
  if (format === "legacy") {
    await writeFile(
      join(root, ".hack/docker-compose.yml"),
      "services:\n  web:\n    image: acme/web:1\n"
    );
    await writeFile(
      join(root, ".hack/hack.config.json"),
      JSON.stringify({ name: "acme-web", min_cli_version: "999.0.0" })
    );
  } else {
    await writeFile(
      join(root, ".hack", format),
      JSON.stringify({
        schema_version: 1,
        name: "acme-web",
        min_cli_version: "999.0.0",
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
        HACK_RUNTIME_BACKEND: "compose",
      },
    }),
  });
  const stdout = result.stdout.toString();
  const stderr = result.stderr.toString();
  return { exit: result.exitCode, stdout, stderr, all: stdout + stderr };
}

test(
  "up --wait without -d or --json is the same usage error in both formats",
  async () => {
    for (const format of ["legacy", "hack.config.json"] as const) {
      const root = await project(format);
      for (const argv of [
        ["up", "--wait"],
        ["up", "--wait", "--env", "dev"],
      ]) {
        const result = run(root, argv);
        expect(result.exit).toBe(1);
        expect(result.stdout).toBe("");
        expect(result.stderr).toContain(UP_WAIT_ON_COMPOSE_REFUSAL);
        expect(result.stderr).toContain("hack up --help");
        expect(result.all).not.toContain(TOO_OLD);
      }
    }
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "up passes the option checks attached, detached and with --wait beside -d or --json",
  async () => {
    const root = await project("hack.config.json");
    for (const argv of [
      ["up"],
      ["up", "--env", "dev"],
      ["up", "--profile", "tools"],
      ["up", "--detach"],
      ["up", "--detach", "--wait"],
      ["up", "--json", "--wait"],
    ]) {
      const result = run(root, argv);
      expect(result.exit).toBe(1);
      expect(result.all).toContain(TOO_OLD);
      expect(result.stderr).not.toContain("--help");
    }
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "every other refused option is a usage error that names it, ahead of prerequisites",
  async () => {
    const root = await project("hack.config.json");
    const cases: readonly (readonly [readonly string[], string, string])[] = [
      [
        ["up", "--target", "local"],
        "hack up: --target is not supported for a native-format project on the Compose backend yet.",
        "hack up --help",
      ],
      [
        ["up", "--detach", "--target", "local"],
        "hack up: --target is not supported for a native-format project on the Compose backend yet.",
        "hack up --help",
      ],
      [
        ["up", "web"],
        "hack up <service> acts on one service, which a native-format project does not support yet. Run hack up for the whole project.",
        "hack up --help",
      ],
      [
        ["up", "--detach", "web"],
        "hack up <service> acts on one service, which a native-format project does not support yet. Run hack up for the whole project.",
        "hack up --help",
      ],
      [
        ["restart", "--wait"],
        "hack restart --wait applies to the native backend. On Compose, run hack up -d --wait after the restart.",
        "hack restart --help",
      ],
      [
        ["down", "--env", "dev"],
        "hack down: --env is set when the project starts.",
        "hack down --help",
      ],
      [
        ["ps", "--profile", "tools"],
        "hack ps: --profile is set when the project starts.",
        "hack ps --help",
      ],
    ];
    for (const [argv, line, help] of cases) {
      const result = run(root, argv);
      expect(result.exit).toBe(1);
      expect(result.stdout).toBe("");
      expect(result.stderr).toContain(line);
      expect(result.stderr).toContain(help);
      expect(result.all).not.toContain(TOO_OLD);
    }
  },
  CLI_TEST_TIMEOUT_MS
);
