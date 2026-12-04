import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

// HACK-2899: `config validate` reads a Compose patch from stdin only with
// --stdin. An inherited stdin that stays open and silent (an agent's pipe or
// socket) must not hang a plain validation.
const ENTRY = resolve(import.meta.dir, "../index.ts");
const COMPILER = requireTestConfigCompiler();
const IMAGE = `sha256:${"a".repeat(64)}`;
const BOUND_MS = 60_000;
const TEST_TIMEOUT_MS = 120_000;
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function fixture(kind: "native" | "compose"): Promise<string> {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-stdin-")));
  roots.push(root);
  const project = join(root, "acme-web");
  await mkdir(join(project, ".hack"), { recursive: true, mode: 0o755 });
  await chmod(project, 0o755);
  if (kind === "native") {
    await writeFile(
      join(project, ".hack/hack.project.json"),
      JSON.stringify({
        schema_version: 1,
        name: "acme-web",
        services: { web: { image: IMAGE } },
      })
    );
  } else {
    await writeFile(
      join(project, ".hack/docker-compose.yml"),
      "services:\n  web:\n    image: acme/web:1\n"
    );
    await writeFile(
      join(project, ".hack/hack.config.json"),
      JSON.stringify({ name: "acme-web" })
    );
  }
  return project;
}

/** Spawn with a stdin pipe that is held open and never written or closed. */
async function withSilentOpenStdin(root: string, argv: readonly string[]) {
  const child = Bun.spawn([process.execPath, "--no-env-file", ENTRY, ...argv], {
    cwd: root,
    env: privateCliEnv({
      root,
      env: {
        HACK_NO_INTERACTIVE: "1",
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
        HACK_CONFIG_COMPILER_BINARY: COMPILER,
      },
    }),
    stdin: "pipe",
    stdout: "pipe",
    stderr: "pipe",
  });
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    child.kill("SIGKILL");
  }, BOUND_MS);
  try {
    const [stdout, stderr, exit] = await Promise.all([
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
      child.exited,
    ]);
    return { stdout, stderr, exit, timedOut };
  } finally {
    clearTimeout(timer);
    child.stdin.end();
  }
}

for (const kind of ["native", "compose"] as const) {
  test(
    `config validate --json does not wait on a silent open stdin (${kind})`,
    async () => {
      const project = await fixture(kind);
      for (const argv of [
        ["config", "validate", "--json", "--path", project],
        ["config", "validate", "--json"],
      ]) {
        const result = await withSilentOpenStdin(project, argv);
        expect(result.timedOut).toBe(false);
        expect(result.exit).toBe(0);
        // The on-disk validation answered, not the patch editor.
        expect(result.stdout).not.toContain("hack.config.v1");
        expect(JSON.parse(result.stdout)).toBeTruthy();
      }
    },
    TEST_TIMEOUT_MS
  );
}

test(
  "--stdin is explicit: it needs --json, refuses file modes, and --branch needs it",
  async () => {
    const project = await fixture("compose");
    const cases: readonly [readonly string[], string][] = [
      [["config", "validate", "--stdin"], "--stdin requires --json."],
      [
        ["config", "validate", "--json", "--stdin", "--domain", "hack.test"],
        "cannot be combined with --file, --profile or --domain",
      ],
      [
        ["config", "validate", "--json", "--branch", "feature"],
        "--branch requires --stdin",
      ],
    ];
    for (const [argv, message] of cases) {
      const result = await withSilentOpenStdin(project, argv);
      expect(result.timedOut).toBe(false);
      expect(result.exit).not.toBe(0);
      expect(`${result.stdout}${result.stderr}`).toContain(message);
    }
  },
  TEST_TIMEOUT_MS
);
