import { afterEach, expect, test } from "bun:test";
import {
  mkdir,
  mkdtemp,
  realpath,
  rm,
  stat,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { YAML } from "bun";

import {
  buildDiscoveredComposeAuto,
  initNextSteps,
  resolveInitComposeBackend,
} from "../src/commands/project.ts";
import {
  type ComposePlan,
  INIT_NATIVE_HTTP_PROBE,
  renderCompose,
} from "../src/init/compose.ts";
import { discoverRepo } from "../src/init/discovery.ts";
import { findComposeBackendFeatures } from "../src/lib/native-compose-backend-features.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { markRepoBoundary } from "./helpers/repo-boundary.ts";

/**
 * HACK-1916: `hack init` with the native backend selected writes a project
 * native `up` accepts and prints only commands that backend accepts. The
 * Compose scaffold and its next steps stay byte-for-byte as before.
 */

const REPO_ROOT = resolve(import.meta.dir, "..");
const tempDirs = new Set<string>();

afterEach(async () => {
  for (const dir of tempDirs) {
    await rm(dir, { recursive: true, force: true });
  }
  tempDirs.clear();
});

async function createTempDir(): Promise<string> {
  // realpath avoids /var vs /private/var mismatches in registry paths.
  const dir = await realpath(
    await mkdtemp(join(tmpdir(), "hack-init-native-"))
  );
  tempDirs.add(dir);
  return dir;
}

type ParsedCompose = {
  services: Record<
    string,
    {
      labels?: Record<string, string>;
      healthcheck?: { "x-hack-http"?: Record<string, unknown> };
      networks?: string[];
    }
  >;
  networks: Record<string, Record<string, unknown>>;
};

function parseCompose(yaml: string): ParsedCompose {
  return YAML.parse(yaml) as ParsedCompose;
}

function upstreamPort(labels: Record<string, string> | undefined): number {
  const match = /\{\{upstreams (\d+)\}\}/.exec(
    labels?.["caddy.reverse_proxy"] ?? ""
  );
  if (!match?.[1]) {
    throw new Error("routed service has no upstream port");
  }
  return Number(match[1]);
}

const PLAN: ComposePlan = {
  name: "synthetic",
  services: [
    {
      name: "web",
      role: "http",
      image: "imbios/bun-node:latest",
      workingDir: "/app",
      command: "bun run dev -- --port 4100 --host 0.0.0.0",
      env: new Map(),
      labels: new Map([
        ["caddy", "synthetic.hack.local"],
        ["caddy.reverse_proxy", "{{upstreams 4100}}"],
        ["caddy.tls", "internal"],
      ]),
      networks: ["hack-dev", "default"],
      httpPort: 4100,
    },
    {
      name: "worker",
      role: "internal",
      image: "imbios/bun-node:latest",
      workingDir: "/app",
      command: "bun run worker",
      env: new Map(),
      labels: new Map(),
      networks: [],
    },
  ],
};

test("resolveInitComposeBackend selects native only for an explicit native backend", () => {
  expect(resolveInitComposeBackend({ HACK_RUNTIME_BACKEND: "native" })).toBe(
    "native"
  );
  expect(resolveInitComposeBackend({ HACK_RUNTIME_BACKEND: "compose" })).toBe(
    "compose"
  );
  expect(resolveInitComposeBackend({})).toBe("compose");
});

test("the Compose scaffold is unchanged when the backend is compose or omitted", () => {
  const omitted = renderCompose(PLAN);
  expect(renderCompose({ ...PLAN, backend: "compose" })).toBe(omitted);
  expect(omitted).not.toContain("x-hack");
  expect(omitted).not.toContain("healthcheck");
  expect(parseCompose(omitted).networks["hack-dev"]).toEqual({
    external: true,
  });
  expect(findComposeBackendFeatures(parseCompose(omitted))).toEqual([]);
});

test("the native scaffold isolates the ingress network and probes each route at its upstream port", () => {
  const yaml = renderCompose({ ...PLAN, backend: "native" });
  const parsed = parseCompose(yaml);

  // Still external for Compose, which ignores the extension; native replaces it.
  expect(parsed.networks["hack-dev"]).toEqual({
    external: true,
    "x-hack-isolated": true,
  });
  expect(findComposeBackendFeatures(parsed)).toEqual([]);

  expect(parsed.services.web?.healthcheck).toEqual({
    "x-hack-http": { port: 4100, ...INIT_NATIVE_HTTP_PROBE },
  });
  // Native never invents a probe for an unrouted service.
  expect(parsed.services.worker?.healthcheck).toBeUndefined();
  expect(yaml).toMatch(
    /# Native readiness: GET \/ on port 4100 inside the container must return 2xx\.\n(.*\n)? {2}web:/
  );
  expect(renderCompose({ ...PLAN, backend: "native" })).toBe(yaml);
});

test("a discovered native scaffold gives every routed service a probe on its own route port", async () => {
  const dir = await createTempDir();
  const repoRoot = join(dir, "repo");
  await mkdir(join(repoRoot, "apps/web"), { recursive: true });
  await mkdir(join(repoRoot, "apps/api"), { recursive: true });
  await writeFile(
    join(repoRoot, "package.json"),
    JSON.stringify({ name: "root", private: true, workspaces: ["apps/*"] })
  );
  await writeFile(
    join(repoRoot, "apps/web/package.json"),
    JSON.stringify({ name: "web", scripts: { dev: "vite" } })
  );
  await writeFile(
    join(repoRoot, "apps/api/package.json"),
    JSON.stringify({ name: "api", scripts: { dev: "bun index.ts" } })
  );
  const discovery = await discoverRepo(repoRoot);
  const parsed = parseCompose(
    await buildDiscoveredComposeAuto({
      repoRoot,
      devHost: "synthetic.hack.local",
      projectSlug: "synthetic",
      candidates: discovery.candidates,
      oauth: { enabled: false, tld: "gy" },
      backend: "native",
    })
  );

  const routed = Object.entries(parsed.services).filter(
    ([, service]) => service.labels?.caddy !== undefined
  );
  expect(routed.length).toBeGreaterThan(0);
  for (const [, service] of routed) {
    expect(service.healthcheck?.["x-hack-http"]?.port).toBe(
      upstreamPort(service.labels)
    );
  }
  expect(findComposeBackendFeatures(parsed)).toEqual([]);
});

test("native next steps name only commands the native backend accepts", () => {
  const native = initNextSteps({
    backend: "native",
    devHost: "synthetic.hack.local",
  });
  const text = [...native.commands, native.autoCommand, native.routing].join(
    "\n"
  );
  expect(text).toContain("HACK_NATIVE_SHARED_SOURCE=1 hack up");
  expect(text).not.toContain("--detach");
  expect(text).not.toContain("global install");
  expect(native.routing).toContain(
    "hack doctor --browser-url https://synthetic.hack.local"
  );

  expect(
    initNextSteps({ backend: "compose", devHost: "synthetic.hack.local" })
  ).toEqual({
    commands: ["hack up", "hack open"],
    autoCommand: "hack up --detach && hack open",
    routing:
      "Check DNS/TLS for synthetic.hack.local; hack global install configures managed global domains (needs sudo).",
  });
});

test("compose next steps name the launcher the user ran", () => {
  // A candidate run passes its launcher; the stable default stays `hack`.
  const candidate = (args: readonly string[]) =>
    ["~/.hack-next/bin/hack-next", ...args].join(" ");
  expect(
    initNextSteps({
      backend: "compose",
      devHost: "synthetic.hack.local",
      command: candidate,
    })
  ).toEqual({
    commands: [
      "~/.hack-next/bin/hack-next up",
      "~/.hack-next/bin/hack-next open",
    ],
    autoCommand:
      "~/.hack-next/bin/hack-next up --detach && ~/.hack-next/bin/hack-next open",
    routing:
      "Check DNS/TLS for synthetic.hack.local; ~/.hack-next/bin/hack-next global install configures managed global domains (needs sudo).",
  });
});

test("native next steps name the launcher the user ran", () => {
  const candidate = (args: readonly string[]) =>
    ["~/.hack-next/bin/hack-next", ...args].join(" ");
  const native = initNextSteps({
    backend: "native",
    devHost: "synthetic.hack.local",
    command: candidate,
  });
  expect(native.commands).toEqual([
    "HACK_NATIVE_SHARED_SOURCE=1 ~/.hack-next/bin/hack-next up   (foreground; keep it running)",
    "~/.hack-next/bin/hack-next open   (from another terminal)",
  ]);
  expect(native.autoCommand).toBe(
    "HACK_NATIVE_SHARED_SOURCE=1 ~/.hack-next/bin/hack-next up (foreground; keep it running), then ~/.hack-next/bin/hack-next open from another terminal"
  );
  expect(native.routing).toContain(
    "check one with ~/.hack-next/bin/hack-next doctor --browser-url https://synthetic.hack.local."
  );
  const text = [...native.commands, native.autoCommand, native.routing].join(
    "\n"
  );
  expect(text).not.toMatch(/(^|[\s=,])hack (up|open|doctor)/);
});

async function runInitAuto(opts: {
  readonly root: string;
  readonly repo: string;
  readonly backend: string | undefined;
  /** Let init discover services (default: --no-discovery). */
  readonly discovery?: boolean;
  readonly name?: string;
  readonly sharedUmask?: boolean;
}): Promise<{ exitCode: number; output: string }> {
  await markRepoBoundary(opts.repo);
  const proc = Bun.spawn({
    cmd: [
      ...(opts.sharedUmask ? ["sh", "-c", 'umask 002; exec "$@"', "init"] : []),
      process.execPath,
      join(REPO_ROOT, "index.ts"),
      "init",
      "--auto",
      "--compose",
      ...(opts.discovery ? [] : ["--no-discovery"]),
      "--name",
      opts.name ?? "synthetic",
      "--path",
      opts.repo,
    ],
    cwd: opts.repo,
    env: privateCliEnv({
      root: opts.root,
      env: {
        HACK_HOME: join(opts.root, "hack-home"),
        HACK_NO_INTERACTIVE: "1",
        HACK_LOGGER: "console",
        NO_COLOR: "1",
        HACK_RUNTIME_BACKEND: opts.backend,
      },
    }),
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, output: `${stdout}\n${stderr}` };
}

test("hack init --auto --compose on the native backend writes a native-startable scaffold and native next steps", async () => {
  const root = await createTempDir();
  const repo = join(root, "repo");
  await mkdir(repo, { recursive: true });

  const result = await runInitAuto({
    root,
    repo,
    backend: "native",
    sharedUmask: true,
  });
  expect(result.exitCode).toBe(0);
  expect(result.output).toContain("HACK_NATIVE_SHARED_SOURCE=1 hack up");
  expect(result.output).not.toContain("--detach");
  expect(result.output).not.toContain("global install");

  for (const path of [
    ".hack",
    ".hack/hack.config.json",
    ".hack/docker-compose.yml",
  ]) {
    expect((await stat(join(repo, path))).mode & 0o022).toBe(0);
  }

  const parsed = parseCompose(
    await Bun.file(join(repo, ".hack", "docker-compose.yml")).text()
  );
  expect(findComposeBackendFeatures(parsed)).toEqual([]);
  expect(parsed.services.app?.healthcheck?.["x-hack-http"]?.port).toBe(
    upstreamPort(parsed.services.app?.labels)
  );
}, 30_000);

test("hack init --auto --compose on the Compose backend keeps the Compose scaffold and next steps", async () => {
  const root = await createTempDir();
  const repo = join(root, "repo");
  await mkdir(repo, { recursive: true });
  // A shared temp parent can have its own repo marker.
  await writeFile(join(root, "package.json"), "{}\n");

  const result = await runInitAuto({ root, repo, backend: undefined });
  expect(result.exitCode).toBe(0);
  expect(result.output).toContain("Next: hack up --detach && hack open");
  expect(result.output).toContain("hack global install configures");
  expect(
    await Bun.file(join(root, ".hack", "docker-compose.yml")).exists()
  ).toBe(false);

  const yaml = await Bun.file(join(repo, ".hack", "docker-compose.yml")).text();
  expect(yaml).not.toContain("x-hack");
  expect(findComposeBackendFeatures(parseCompose(yaml))).toEqual([]);
}, 30_000);

test("hack init --auto --compose refuses an existing .hack/ with a coded line, no stack and non-interactive next steps (HACK-2069)", async () => {
  for (const backend of [undefined, "native"] as const) {
    const root = await createTempDir();
    const repo = join(root, "repo");
    await mkdir(repo, { recursive: true });

    expect((await runInitAuto({ root, repo, backend })).exitCode).toBe(0);
    const configPath = join(repo, ".hack", "hack.config.json");
    const before = await Bun.file(configPath).text();

    const again = await runInitAuto({ root, repo, backend });
    expect(again.exitCode).toBe(1);
    expect(again.output).toContain("E_PROJECT_EXISTS:");
    expect(again.output).toContain(
      ".hack/ already exists, so this project is already initialized; nothing was written."
    );
    expect(again.output).toContain(
      `Next: ${initNextSteps({ backend: backend ?? "compose", devHost: "x" }).autoCommand}.`
    );
    expect(again.output).toContain(
      "hack init --auto --compose --with <claude|codex>"
    );
    // The old advice needed an interactive run; a refusal needs no stack.
    expect(again.output).not.toContain("Run without --auto");
    expect(again.output).not.toMatch(/^\s+at\s/m);
    expect(await Bun.file(configPath).text()).toBe(before);
  }
}, 60_000);

test("hack init --auto --compose says when it wrote a placeholder, and stays quiet when it found a service", async () => {
  // Found while dogfooding: a repository with nothing discovery recognises
  // got a Bun "dev" placeholder, "Initialized" and "Next: hack up", and the
  // first up failed with the missing script.
  const root = await createTempDir();
  const empty = join(root, "no-service");
  await mkdir(empty, { recursive: true });
  await writeFile(join(empty, "main.py"), 'print("hi")\n');
  const missed = await runInitAuto({
    root,
    repo: empty,
    backend: "compose",
    discovery: true,
    name: "no-service",
  });
  expect(missed.exitCode).toBe(0);
  expect(missed.output).toContain(
    "No runnable service was found in this repository"
  );
  expect(missed.output).toContain('placeholder service "app"');
  expect(missed.output).toContain(
    "Next: edit .hack/docker-compose.yml, then hack up"
  );

  const found = join(root, "has-service");
  await mkdir(found, { recursive: true });
  await writeFile(
    join(found, "package.json"),
    JSON.stringify({ name: "has-service", scripts: { dev: "bun server.ts" } })
  );
  const discovered = await runInitAuto({
    root,
    repo: found,
    backend: "compose",
    discovery: true,
    name: "has-service",
  });
  expect(discovered.exitCode).toBe(0);
  expect(discovered.output).not.toContain("placeholder");
  expect(discovered.output).toContain("Next: hack up");

  // --no-discovery asked for the minimal scaffold: its output is unchanged.
  const skippedRepo = join(root, "skipped");
  await mkdir(skippedRepo, { recursive: true });
  const skipped = await runInitAuto({
    root,
    repo: skippedRepo,
    backend: "compose",
    name: "skipped",
  });
  expect(skipped.exitCode).toBe(0);
  expect(skipped.output).not.toContain("placeholder");
  expect(skipped.output).toContain("Next: hack up --detach && hack open");
}, 30_000);
