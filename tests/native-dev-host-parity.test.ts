import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

// HACK-2854: dev_host means the same in a native-format project as in the
// legacy file: it sets the project host, a branch instance is
// <branch>.<dev_host>, and a route's own origin (routes.origin) wins.
const CLI_TEST_TIMEOUT_MS = 240_000;
const COMPILER = requireTestConfigCompiler();
const DEV_HOST = "acme-web.example.test";
const IMAGE = `sha256:${"a".repeat(64)}`;
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

type Format = "legacy" | "hack.config.json" | "hack.project.json";

async function project(
  format: Format,
  extra: Record<string, unknown> = {}
): Promise<string> {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-devhost-")));
  roots.push(root);
  await mkdir(join(root, ".hack"), { mode: 0o755 });
  if (format === "legacy") {
    await writeFile(
      join(root, ".hack/docker-compose.yml"),
      `services:\n  web:\n    image: acme/web:1\n    labels:\n      caddy: ${DEV_HOST}\n      caddy.reverse_proxy: "{{upstreams 3000}}"\n`
    );
    await writeFile(
      join(root, ".hack/hack.config.json"),
      JSON.stringify({ name: "acme-web", dev_host: DEV_HOST })
    );
  } else {
    await writeFile(
      join(root, ".hack", format),
      JSON.stringify({
        schema_version: 1,
        name: "acme-web",
        dev_host: DEV_HOST,
        services: { web: { image: IMAGE } },
        routes: {
          http: {
            web: { service: "web", port: 3000, hostname: "project" },
            api: { service: "web", port: 3001, hostname: "api" },
          },
        },
        ...extra,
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
        HACK_CONFIG_COMPILER_BINARY: COMPILER,
      },
    }),
  });
  return {
    exit: result.exitCode,
    stdout: result.stdout.toString(),
    stderr: result.stderr.toString(),
  };
}

function json(output: { readonly stdout: string }): Record<string, unknown> {
  return JSON.parse(output.stdout) as Record<string, unknown>;
}

function routing(output: { readonly stdout: string }) {
  return json(output).routing_resolution as Record<string, unknown> & {
    readonly routes: Record<string, { readonly origin: string }>;
  };
}

test(
  "a native project's dev_host gives the same URL as the legacy file",
  async () => {
    // Branch hosts (<branch>.<dev_host>) are covered by the compiler's
    // routing tests; no CLI command previews a native branch without
    // starting it.
    const before = run(await project("legacy"), ["open", "--json"]);
    expect(before.exit).toBe(0);
    expect(json(before).url).toBe(`https://${DEV_HOST}`);
    for (const format of ["hack.config.json", "hack.project.json"] as const) {
      const after = run(await project(format), [
        "config",
        "validate",
        "--json",
      ]);
      expect(after.exit).toBe(0);
      const url = json(before).url;
      const resolution = routing(after);
      expect(resolution.open_origin).toBe(url);
      expect(resolution.project_origin_source).toBe("dev_host");
      expect(resolution.routes.web?.origin).toBe(String(url));
      // A route hostname is a subdomain of the dev host.
      expect(resolution.routes.api?.origin).toBe(`https://api.${DEV_HOST}`);
    }
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "routes.origin wins over dev_host, and validate says so",
  async () => {
    const native = await project("hack.project.json", {
      routes: {
        origin: "https://web.example.test",
        http: { web: { service: "web", port: 3000, hostname: "project" } },
      },
    });
    const machine = run(native, ["config", "validate", "--json"]);
    expect(machine.exit).toBe(0);
    expect(routing(machine)).toMatchObject({
      project_origin: "https://web.example.test",
      project_origin_source: "route_origin",
      overridden_dev_host: DEV_HOST,
    });
    const human = run(native, ["config", "validate"]);
    expect(human.exit).toBe(0);
    expect(human.stdout).toContain(
      `Project origin: https://web.example.test from routes.origin, which wins over dev_host ${DEV_HOST}.`
    );
    const plain = run(await project("hack.config.json"), [
      "config",
      "validate",
    ]);
    expect(plain.stdout).toContain(
      `Project origin: https://${DEV_HOST} from dev_host.`
    );
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "a dev_host that is not a domain is refused at /dev_host",
  async () => {
    const native = await project("hack.project.json", {
      dev_host: "https://acme-web.example.test",
    });
    const result = run(native, ["config", "validate", "--json"]);
    expect(result.exit).toBe(1);
    expect(json(result)).toMatchObject({
      ok: false,
      diagnostics: [{ code: "invalid_domain", pointer: "/dev_host" }],
    });
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "without routes, dev_host changes nothing at up (nothing is served)",
  async () => {
    for (const format of ["hack.config.json", "hack.project.json"] as const) {
      const outcomes: string[] = [];
      for (const extra of [{}, { dev_host: undefined }]) {
        const root = await project(format, { routes: undefined, ...extra });
        const result = run(root, ["up", "--json"]);
        outcomes.push(
          JSON.stringify({
            exit: result.exit,
            stdout: result.stdout.replaceAll(root, "ROOT"),
          })
        );
      }
      expect(outcomes[0]).toBe(outcomes[1]);
      expect(outcomes[0]).not.toContain("routing");
      // The plan carries dev_host but asks for no routing, and the human
      // report says what dev_host still does.
      const root = await project(format, { routes: undefined });
      const plan = run(root, ["config", "plan", "--json"]);
      expect(plan.exit).toBe(0);
      expect(json(plan).plan).toMatchObject({ dev_host: DEV_HOST });
      expect(json(plan).routing_resolution).toBeUndefined();
      const human = run(root, ["config", "plan"]);
      expect(human.stdout).toContain(
        `dev_host ${DEV_HOST} sets HACK_DEV_HOST; no routes are declared, so nothing is served at it.`
      );
    }
  },
  CLI_TEST_TIMEOUT_MS
);
