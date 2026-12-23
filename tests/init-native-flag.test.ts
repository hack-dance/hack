import { afterEach, expect, test } from "bun:test";
import {
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { renderNativeProjectConfigJson } from "../src/init/native-config.ts";
import {
  assertNativeInitConfigAccepted,
  findNativeInexpressibleComposeFields,
  initNativeNextSteps,
  nativeInitComposeRefusal,
  renderNativeHackFolderReadme,
} from "../src/init/native-init.ts";
import { HackCliError } from "../src/lib/cli-result.ts";
import { nativeAuthoredImageReferences } from "../src/lib/native-authored-image-references.ts";
import {
  nativeStartPreview,
  nativeStartRefusals,
} from "../src/lib/native-authored-start-admission.ts";
import { resolveNativeConfig } from "../src/lib/native-config-compiler.ts";
import { assertNativeFormatProjectDirectory } from "../src/lib/project-input-selection.ts";
import { upsertProjectRegistration } from "../src/lib/projects-registry.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

/**
 * HACK-2854 / HACK-3074: plain `hack init` (interactive and `--auto`) writes
 * one native-format project file (`.hack/hack.config.json` with
 * `schema_version`), no Compose file and no second project file, registers the
 * project, and prints only commands that work for that format. Every refusal
 * writes nothing. `--compose` writes the legacy Compose layout, and `--native`
 * stays accepted as a compatibility alias.
 *
 * The CLI runs from source in a private HOME with an isolated Docker client,
 * so no engine is contacted. Starting the written project is covered by the
 * `init-native-compose-backend` e2e scenario.
 */

const ENTRY = resolve(import.meta.dir, "../index.ts");
const INTERACTIVE_INIT_RUNNER = resolve(
  import.meta.dir,
  "helpers",
  "interactive-init-runner.ts"
);
const COMPILER = requireTestConfigCompiler();
const SPAWN_TIMEOUT_MS = 120_000;
const NEXT_STEPS = "hack config validate && hack up --detach && hack open";
const roots: string[] = [];

afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

type Fixture = {
  readonly root: string;
  readonly repo: string;
  readonly hackDir: string;
  readonly hackHome: string;
};

async function fixture(name = "acme-web"): Promise<Fixture> {
  // realpath avoids /var vs /private/var mismatches in registry paths.
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-init-nf-")));
  roots.push(root);
  const repo = join(root, name);
  await mkdir(repo, { recursive: true });
  // A package.json marks the repository root for init. It has no scripts, so
  // discovery finds nothing to run until a test adds one.
  await writeFile(join(repo, "package.json"), `${JSON.stringify({ name })}\n`);
  return {
    root,
    repo,
    hackDir: join(repo, ".hack"),
    hackHome: join(root, "hack-home"),
  };
}

async function withDevScript(fx: Fixture, script: string): Promise<void> {
  await writeFile(
    join(fx.repo, "package.json"),
    `${JSON.stringify({ name: "acme-web", scripts: { dev: script } })}\n`
  );
}

type Run = { readonly exitCode: number; readonly output: string };

async function spawn(opts: {
  readonly fx: Fixture;
  readonly cmd: readonly string[];
  readonly env?: Readonly<Record<string, string | undefined>>;
}): Promise<Run & { readonly stdout: string }> {
  const child = Bun.spawn({
    cmd: [process.execPath, ...opts.cmd],
    cwd: opts.fx.repo,
    env: privateCliEnv({
      root: opts.fx.root,
      env: {
        HACK_HOME: opts.fx.hackHome,
        HACK_NO_INTERACTIVE: "1",
        HACK_LOGGER: "console",
        NO_COLOR: "1",
        HACK_CONFIG_COMPILER_BINARY: COMPILER,
        ...opts.env,
      },
    }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  return { exitCode, stdout, output: `${stdout}\n${stderr}` };
}

function hack(
  fx: Fixture,
  args: readonly string[],
  env?: Readonly<Record<string, string | undefined>>
) {
  return spawn({ fx, cmd: ["--no-env-file", ENTRY, ...args], env });
}

async function readConfig(fx: Fixture): Promise<Record<string, unknown>> {
  return JSON.parse(
    await readFile(join(fx.hackDir, "hack.config.json"), "utf8")
  ) as Record<string, unknown>;
}

async function registeredNames(fx: Fixture): Promise<readonly string[]> {
  const file = Bun.file(join(fx.hackHome, "projects.json"));
  if (!(await file.exists())) {
    return [];
  }
  const registry = (await file.json()) as {
    readonly projects: readonly { readonly name: string }[];
  };
  return registry.projects.map((project) => project.name);
}

async function exists(path: string): Promise<boolean> {
  return await Bun.file(path).exists();
}

/** No `.hack/` and no registration: the refusal wrote nothing. */
async function expectNothingWritten(fx: Fixture): Promise<void> {
  expect(await readdir(fx.repo)).not.toContain(".hack");
  expect(await registeredNames(fx)).toEqual([]);
}

const COMPOSE_APP_MOUNT = { source: ".", target: "/app", access: "read-write" };
const NATIVE_APP_MOUNT = { source: ".", target: "/app", access: "read-only" };

test(
  "init --auto writes one native-format project file by default, registers it, and it validates",
  async () => {
    const fx = await fixture();
    await withDevScript(fx, "vite --port 5173");

    const init = await hack(fx, ["init", "--auto"]);
    expect(init.exitCode, init.output).toBe(0);

    const entries = await readdir(fx.hackDir);
    expect(entries).toEqual(
      expect.arrayContaining([
        ".gitignore",
        "README.md",
        "hack.config.json",
        "hack.env.default.yaml",
      ])
    );
    expect(entries).not.toContain("docker-compose.yml");
    expect(entries).not.toContain("hack.project.json");
    expect(await readConfig(fx)).toEqual({
      schema_version: 1,
      name: "acme-web",
      dev_host: "acme-web.hack.local",
      services: {
        "acme-web": {
          image: "imbios/bun-node:latest",
          working_directory: "/app",
          command: { shell: "bun run dev -- --port 5173 --host 0.0.0.0" },
          mounts: [COMPOSE_APP_MOUNT],
        },
      },
      routes: {
        http: {
          "acme-web": { service: "acme-web", port: 5173, hostname: "project" },
        },
      },
    });

    // Next steps are the commands that work for this format today.
    expect(init.output).toContain(`Next: ${NEXT_STEPS}`);
    expect(init.output).toContain("hack global install");
    expect(init.output).not.toContain("placeholder");
    const readme = await readFile(join(fx.hackDir, "README.md"), "utf8");
    for (const command of [
      "hack config validate",
      "hack up --detach",
      "hack open",
    ]) {
      expect(readme).toContain(command);
    }
    expect(readme).not.toContain("docker-compose.yml");

    expect(await registeredNames(fx)).toEqual(["acme-web"]);

    const validate = await hack(fx, ["config", "validate"]);
    expect(validate.exitCode, validate.output).toBe(0);
    expect(validate.output).toContain("Native configuration is valid");

    // HACK-3022: registration by init is enough for the listing to name the
    // project, with the services its file declares and no format refusal.
    // Nothing runs here, so its state is stopped (or unknown without an engine).
    const projects = await hack(fx, ["projects", "--json"]);
    expect(projects.exitCode, projects.output).toBe(0);
    const listed = (
      JSON.parse(projects.stdout) as {
        readonly projects: readonly Record<string, unknown>[];
      }
    ).projects;
    expect(listed.map((project) => project.name)).toEqual(["acme-web"]);
    expect(listed[0]).toMatchObject({
      kind: "registered",
      dev_host: "acme-web.hack.local",
      defined_services: ["acme-web"],
    });
    expect(listed[0]).not.toHaveProperty("input_diagnostic");
    expect(["stopped", "unknown"]).toContain(String(listed[0]?.status));
    expect(listed[0]?.runtime_status).toBe(listed[0]?.status);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "init --auto --native stays accepted as a compatibility alias for the native format",
  async () => {
    const fx = await fixture();
    await withDevScript(fx, "vite --port 5173");

    const init = await hack(fx, ["init", "--auto", "--native"]);
    expect(init.exitCode, init.output).toBe(0);
    const entries = await readdir(fx.hackDir);
    expect(entries).not.toContain("docker-compose.yml");
    expect(entries).not.toContain("hack.project.json");
    expect((await readConfig(fx)).schema_version).toBe(1);
    expect(init.output).toContain(`Next: ${NEXT_STEPS}`);

    const validate = await hack(fx, ["config", "validate"]);
    expect(validate.exitCode, validate.output).toBe(0);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "a workspace gets one route at the dev host and the rest on subdomains",
  async () => {
    const fx = await fixture("acme-shop");
    await writeFile(
      join(fx.repo, "package.json"),
      `${JSON.stringify({ name: "acme-shop", workspaces: ["apps/*"] })}\n`
    );
    for (const [app, port] of [
      ["web", 3000],
      ["api", 4000],
    ] as const) {
      await mkdir(join(fx.repo, "apps", app), { recursive: true });
      await writeFile(
        join(fx.repo, "apps", app, "package.json"),
        `${JSON.stringify({
          name: `@acme/${app}`,
          scripts: { dev: `vite --port ${port}` },
        })}\n`
      );
    }

    const init = await hack(fx, ["init", "--auto"]);
    expect(init.exitCode, init.output).toBe(0);
    const config = (await readConfig(fx)) as {
      readonly services: Record<string, { readonly working_directory: string }>;
      readonly routes: {
        readonly http: Record<string, { readonly hostname: string }>;
      };
    };
    expect(Object.keys(config.services).sort()).toEqual(["api", "web"]);
    expect(config.services.api?.working_directory).toBe("/app/apps/api");
    const hostnames = Object.values(config.routes.http).map(
      (route) => route.hostname
    );
    expect(hostnames.filter((hostname) => hostname === "project")).toHaveLength(
      1
    );
    expect(new Set(hostnames).size).toBe(2);

    const validate = await hack(fx, ["config", "validate"]);
    expect(validate.exitCode, validate.output).toBe(0);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "a repo with nothing to run gets a placeholder service and is told to edit the file first",
  async () => {
    const fx = await fixture("acme-blank");
    const init = await hack(fx, ["init", "--auto"]);
    expect(init.exitCode, init.output).toBe(0);
    expect(Object.keys((await readConfig(fx)).services as object)).toEqual([
      "app",
    ]);
    expect(init.output).toContain(
      '.hack/hack.config.json has a placeholder service "app"'
    );
    expect(init.output).toContain(
      `Next: edit .hack/hack.config.json, then ${NEXT_STEPS}`
    );
    // `--with` requires --compose, so the native notice must not offer it.
    expect(init.output).not.toContain("--with");
  },
  SPAWN_TIMEOUT_MS
);

test(
  "--oauth is carried into the file and the README names the alias host",
  async () => {
    const fx = await fixture("acme-auth");
    const init = await hack(fx, ["init", "--auto", "--manual", "--oauth"]);
    expect(init.exitCode, init.output).toBe(0);
    expect((await readConfig(fx)).oauth).toEqual({ enabled: true, tld: "gy" });
    expect(await readFile(join(fx.hackDir, "README.md"), "utf8")).toContain(
      "https://acme-auth.hack.gy"
    );
    // An explicit --manual asked for the minimal scaffold: no placeholder note.
    expect(init.output).not.toContain("placeholder");
    const validate = await hack(fx, ["config", "validate"]);
    expect(validate.exitCode, validate.output).toBe(0);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "a project with no routed service gets no routes or open preference, and steps that end with ps",
  async () => {
    const fx = await fixture();
    // A worker script: discovery drafts it as an internal service.
    await withDevScript(fx, "bun worker.ts");

    const init = await hack(fx, ["init", "--auto"]);
    expect(init.exitCode, init.output).toBe(0);
    const config = JSON.parse(
      await readFile(join(fx.hackDir, "hack.config.json"), "utf8")
    );
    expect(Object.keys(config)).toEqual([
      "schema_version",
      "name",
      "dev_host",
      "services",
    ]);
    expect(Object.keys(config.services)).toHaveLength(1);
    expect(init.output).toContain(
      "Next: hack config validate && hack up --detach && hack ps"
    );
    expect(init.output).toContain("No service has an HTTP route");
    expect(init.output).not.toContain("hack open");
    expect(init.output).not.toContain("global proxy");
    expect(await readFile(join(fx.hackDir, "README.md"), "utf8")).toContain(
      "No service has an HTTP route yet"
    );

    const validate = await hack(fx, ["config", "validate"]);
    expect(validate.exitCode, validate.output).toBe(0);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "an existing Compose file with ports, env_file or build args is refused by field and nothing is written",
  async () => {
    const fx = await fixture();
    await withDevScript(fx, "vite --port 5173");
    await writeFile(
      join(fx.repo, "docker-compose.yml"),
      [
        "services:",
        "  web:",
        "    image: acme/web:1",
        "    ports:",
        '      - "3000:3000"',
        "    env_file: .env",
        "  api:",
        "    build:",
        "      context: .",
        "      args:",
        "        VERSION: dev",
        "  worker:",
        "    image: acme/worker:1",
        "",
      ].join("\n")
    );

    const init = await hack(fx, ["init", "--auto"]);
    expect(init.exitCode).toBe(1);
    expect(init.output).toContain("E_USAGE");
    expect(init.output).toContain("hack init wrote nothing");
    for (const field of [
      "docker-compose.yml: services.web.ports, services.web.env_file, services.api.build.args.",
      "Run hack init --compose for the Compose format.",
    ]) {
      expect(init.output).toContain(field);
    }
    expect(init.output).not.toContain("services.worker");
    await expectNothingWritten(fx);

    // The same repo still initializes in the legacy Compose format with --compose.
    const compose = await hack(fx, ["init", "--auto", "--compose"]);
    expect(compose.exitCode, compose.output).toBe(0);
    expect(await exists(join(fx.hackDir, "docker-compose.yml"))).toBe(true);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "an existing Compose file without those fields is allowed, and one that cannot be read is named",
  async () => {
    const fx = await fixture();
    await withDevScript(fx, "vite --port 5173");
    await writeFile(
      join(fx.repo, "docker-compose.yml"),
      "services:\n  db:\n    image: postgres:17\n    ports: []\n"
    );
    await writeFile(join(fx.repo, "compose.yaml"), "- not\n- a mapping\n");

    const init = await hack(fx, ["init", "--auto"]);
    expect(init.exitCode, init.output).toBe(0);
    expect(init.output).toContain("existing compose found at");
    expect(init.output).toContain(
      "compose.yaml could not be read as a Compose file, so it was not checked for fields the native format cannot express (ports, env_file, build args)."
    );
    expect((await readConfig(fx)).schema_version).toBe(1);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "an existing .hack/ is never converted or overwritten",
  async () => {
    const fx = await fixture();
    await withDevScript(fx, "vite --port 5173");
    const compose = await hack(fx, ["init", "--auto", "--compose"]);
    expect(compose.exitCode, compose.output).toBe(0);
    const before = await readFile(join(fx.hackDir, "hack.config.json"), "utf8");
    expect(JSON.parse(before)).not.toHaveProperty("schema_version");

    const native = await hack(fx, ["init", "--auto"]);
    expect(native.exitCode).toBe(1);
    expect(native.output).toContain("E_PROJECT_EXISTS");
    expect(native.output).toContain("nothing was written");
    expect(await readFile(join(fx.hackDir, "hack.config.json"), "utf8")).toBe(
      before
    );
    expect(await exists(join(fx.hackDir, "docker-compose.yml"))).toBe(true);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "running init again refuses and leaves the project file unchanged",
  async () => {
    const fx = await fixture();
    await withDevScript(fx, "vite --port 5173");
    const first = await hack(fx, ["init", "--auto"]);
    expect(first.exitCode, first.output).toBe(0);
    const before = await readFile(join(fx.hackDir, "hack.config.json"), "utf8");

    // Plain init and --native both report what to do next; --compose hits the
    // legacy-format guard.
    for (const [args, refusal] of [
      [
        ["init", "--auto"],
        "E_PROJECT_EXISTS: This project already has a native-format project file (.hack/hack.config.json); nothing was written. Next: hack config validate && hack up --detach && hack open.",
      ],
      [
        ["init", "--auto", "--native"],
        "E_PROJECT_EXISTS: This project already has a native-format project file (.hack/hack.config.json); nothing was written. Next: hack config validate && hack up --detach && hack open.",
      ],
      [["init", "--auto", "--compose"], "E_NATIVE_PROJECT_UNSUPPORTED"],
    ] as const) {
      const again = await hack(fx, args);
      expect(again.exitCode).toBe(1);
      expect(again.output).toContain(refusal);
      expect(await readFile(join(fx.hackDir, "hack.config.json"), "utf8")).toBe(
        before
      );
      expect(await exists(join(fx.hackDir, "docker-compose.yml"))).toBe(false);
    }
  },
  SPAWN_TIMEOUT_MS
);

test(
  "--with without --compose (and --native with --with) is a usage error and writes nothing",
  async () => {
    for (const args of [
      ["init", "--auto", "--with", "claude"],
      ["init", "--auto", "--native", "--with", "claude"],
    ] as const) {
      const fx = await fixture();
      const init = await hack(fx, args);
      expect(init.exitCode).toBe(1);
      expect(init.output).toContain(
        "--with requires --compose: hack init writes the native format by default, and the onboarding prompt covers the Compose format only."
      );
      await expectNothingWritten(fx);
    }
  },
  SPAWN_TIMEOUT_MS
);

test(
  "--compose and --native cannot be combined and write nothing",
  async () => {
    const fx = await fixture();
    const init = await hack(fx, ["init", "--auto", "--compose", "--native"]);
    expect(init.exitCode).toBe(1);
    expect(init.output).toContain("--compose and --native cannot be combined.");
    await expectNothingWritten(fx);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "a value the config compiler refuses stops init before any write",
  async () => {
    const fx = await fixture();
    // Init's own dev-host check allows an underscore; the native format does not.
    const init = await hack(fx, [
      "init",
      "--auto",
      "--dev-host",
      "acme_web.hack.local",
    ]);
    expect(init.exitCode).toBe(1);
    expect(init.output).toContain("E_CONFIG_INVALID");
    expect(init.output).toContain("wrote nothing");
    expect(init.output).toContain("/dev_host: invalid_domain");
    await expectNothingWritten(fx);

    // The legacy Compose format keeps accepting the same value.
    const compose = await hack(fx, [
      "init",
      "--auto",
      "--compose",
      "--dev-host",
      "acme_web.hack.local",
    ]);
    expect(compose.exitCode, compose.output).toBe(0);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "a missing config compiler stops init before any write",
  async () => {
    const fx = await fixture();
    const init = await hack(fx, ["init", "--auto"], {
      HACK_CONFIG_COMPILER_BINARY: join(fx.root, "no-such-compiler"),
    });
    expect(init.exitCode).toBe(1);
    expect(init.output).toContain("E_CONFIG_INVALID");
    expect(init.output).toContain(
      "the config compiler could not check the project file"
    );
    await expectNothingWritten(fx);
  },
  SPAWN_TIMEOUT_MS
);

test(
  "init --auto for a plain Node project passes native config validate and start admission",
  async () => {
    const fx = await fixture("node-demo");
    await writeFile(
      join(fx.repo, "package.json"),
      `${JSON.stringify({
        name: "node-demo",
        private: true,
        scripts: { dev: "node index.js" },
      })}\n`
    );
    await writeFile(join(fx.repo, "index.js"), "console.log('ready');\n");

    const init = await hack(fx, ["init", "--auto"], {
      HACK_RUNTIME_BACKEND: "native",
    });
    expect(init.exitCode, init.output).toBe(0);
    expect(init.output).toContain(NEXT_STEPS);
    expect(init.output).toContain(
      "hack doctor --browser-url https://node-demo.hack.local"
    );
    expect(init.output).not.toContain("written for the Compose engine");

    const config = await readConfig(fx);
    expect(Object.hasOwn(config, "open")).toBe(false);
    expect(Object.hasOwn(config, "oauth")).toBe(false);
    expect(config).toMatchObject({
      schema_version: 1,
      name: "node-demo",
      services: {
        "node-demo": {
          mounts: [NATIVE_APP_MOUNT],
        },
      },
      routes: {
        http: {
          "node-demo": {
            service: "node-demo",
            port: 3000,
            hostname: "project",
          },
        },
      },
    });
    expect(await readFile(join(fx.hackDir, "README.md"), "utf8")).toContain(
      '"access": "read-only"'
    );

    // Validate through the CLI with the native engine selected, and verify the
    // plan passes the native start admission and image-reference checks `up` uses.
    const validate = await hack(fx, ["config", "validate", "--json"], {
      HACK_RUNTIME_BACKEND: "native",
    });
    expect(validate.exitCode, validate.output).toBe(0);
    const validated = JSON.parse(validate.stdout) as {
      readonly ok: boolean;
      readonly plan: unknown;
      readonly routing_resolution: unknown;
      readonly native_start?: { readonly unsupported: readonly string[] };
    };
    expect(validated.ok).toBe(true);
    expect(
      nativeStartRefusals(validated.plan, validated.routing_resolution, {
        https: true,
      })
    ).toEqual([]);
    expect(
      nativeStartPreview(validated.plan, validated.routing_resolution, {
        https: true,
      })
    ).toBeUndefined();
    expect(nativeAuthoredImageReferences(validated.plan).refused).toEqual([]);

    // Global config `runtime.engine = "native"` (without HACK_RUNTIME_BACKEND)
    // must select the same read-only checkout mount admitted by native start.
    const globalNativeFx = await fixture("node-global-native");
    await mkdir(globalNativeFx.hackHome, { recursive: true });
    await writeFile(
      join(globalNativeFx.hackHome, "hack.config.json"),
      `${JSON.stringify({ runtime: { engine: "native" } })}\n`
    );
    await writeFile(
      join(globalNativeFx.repo, "package.json"),
      `${JSON.stringify({
        name: "node-global-native",
        private: true,
        scripts: { dev: "node index.js" },
      })}\n`
    );
    const globalInit = await hack(globalNativeFx, ["init", "--auto"]);
    expect(globalInit.exitCode, globalInit.output).toBe(0);
    expect(await readConfig(globalNativeFx)).toMatchObject({
      services: {
        "node-global-native": {
          mounts: [NATIVE_APP_MOUNT],
        },
      },
    });
    const globalValidate = await hack(globalNativeFx, [
      "config",
      "validate",
      "--json",
    ]);
    expect(globalValidate.exitCode, globalValidate.output).toBe(0);
    const globalValidated = JSON.parse(globalValidate.stdout) as {
      readonly ok: boolean;
      readonly plan: unknown;
      readonly routing_resolution: unknown;
    };
    expect(globalValidated.ok).toBe(true);
    expect(
      nativeStartRefusals(
        globalValidated.plan,
        globalValidated.routing_resolution,
        { https: true }
      )
    ).toEqual([]);

    // With --oauth explicitly requested, oauth is emitted and still admitted on native.
    const oauthFx = await fixture("node-oauth");
    await writeFile(
      join(oauthFx.repo, "package.json"),
      `${JSON.stringify({
        name: "node-oauth",
        private: true,
        scripts: { dev: "node index.js" },
      })}\n`
    );
    const oauthInit = await hack(oauthFx, ["init", "--auto", "--oauth"], {
      HACK_RUNTIME_BACKEND: "native",
    });
    expect(oauthInit.exitCode, oauthInit.output).toBe(0);
    const oauthConfig = await readConfig(oauthFx);
    expect(Object.hasOwn(oauthConfig, "open")).toBe(false);
    expect(oauthConfig.oauth).toEqual({ enabled: true, tld: "gy" });
    const oauthValidate = await hack(
      oauthFx,
      ["config", "validate", "--json"],
      { HACK_RUNTIME_BACKEND: "native" }
    );
    expect(oauthValidate.exitCode, oauthValidate.output).toBe(0);
    const oauthValidated = JSON.parse(oauthValidate.stdout) as {
      readonly ok: boolean;
      readonly plan: unknown;
      readonly routing_resolution: unknown;
    };
    expect(oauthValidated.ok).toBe(true);
    expect(
      nativeStartRefusals(
        oauthValidated.plan,
        oauthValidated.routing_resolution,
        { https: true }
      )
    ).toEqual([]);
    expect(nativeAuthoredImageReferences(oauthValidated.plan).refused).toEqual(
      []
    );
  },
  SPAWN_TIMEOUT_MS
);

test(
  "with --compose init writes the legacy Compose layout and its own next steps",
  async () => {
    const fx = await fixture();
    await withDevScript(fx, "vite --port 5173");
    const init = await hack(fx, ["init", "--auto", "--compose"]);
    expect(init.exitCode, init.output).toBe(0);
    expect(await exists(join(fx.hackDir, "docker-compose.yml"))).toBe(true);
    expect(await readConfig(fx)).not.toHaveProperty("schema_version");
    expect(await readConfig(fx)).not.toHaveProperty("services");
    expect(init.output).toContain("Next: hack up --detach && hack open");
    expect(init.output).not.toContain("config validate");
    expect(init.output).not.toContain("native");
  },
  SPAWN_TIMEOUT_MS
);

test(
  "interactive init asks the wizard for the native file by default and writes it last",
  async () => {
    const fx = await fixture("acme-wizard");
    const emptyPath = join(fx.root, "empty-path");
    await mkdir(emptyPath);
    const run = await spawn({
      fx,
      cmd: [INTERACTIVE_INIT_RUNNER, fx.repo, "none"],
      env: { PATH: emptyPath, HACK_NO_INTERACTIVE: undefined },
    });
    expect(run.exitCode, run.output).toBe(0);

    const entries = await readdir(fx.hackDir);
    expect(entries).toEqual(
      expect.arrayContaining([
        ".gitignore",
        "README.md",
        "hack.config.json",
        "hack.env.default.yaml",
      ])
    );
    expect(entries).not.toContain("docker-compose.yml");
    expect(entries).not.toContain("hack.project.json");
    expect(await readConfig(fx)).toMatchObject({
      schema_version: 1,
      name: "acme-wizard",
      routes: { http: { app: { hostname: "project" } } },
    });
    expect(await registeredNames(fx)).toEqual(["acme-wizard"]);
    for (const line of [
      "Wrote: .hack/hack.config.json (native format)",
      "hack config validate",
      "hack up --detach",
      "hack open",
    ]) {
      expect(run.output).toContain(line);
    }
  },
  SPAWN_TIMEOUT_MS
);

test("the Compose field scan lists only fields that are set", async () => {
  const fx = await fixture();
  await writeFile(
    join(fx.repo, "docker-compose.yml"),
    [
      "services:",
      "  quiet:",
      "    image: acme/quiet:1",
      "    ports: []",
      "    env_file: []",
      "    build: .",
      "  empty-args:",
      "    build:",
      "      context: .",
      "      args: {}",
      "  listed:",
      "    env_file:",
      "      - .env",
      "    build:",
      "      args:",
      "        - VERSION",
      "",
    ].join("\n")
  );
  await writeFile(
    join(fx.repo, "compose.yml"),
    "services:\n  edge:\n    ports:\n      - 8080\n"
  );
  await writeFile(join(fx.repo, "compose.yaml"), "services: [\n");

  const scan = await findNativeInexpressibleComposeFields({
    repoRoot: fx.repo,
  });
  expect(
    scan.fields.map(({ file, service, field }) => [file, service, field]).sort()
  ).toEqual([
    ["compose.yml", "edge", "ports"],
    ["docker-compose.yml", "listed", "build.args"],
    ["docker-compose.yml", "listed", "env_file"],
  ]);
  expect(scan.unreadable).toEqual(["compose.yaml"]);
});

test(
  "the Compose field scan sees fields inherited through anchors and merge keys",
  async () => {
    const fx = await fixture();
    await writeFile(
      join(fx.repo, "docker-compose.yml"),
      [
        "x-app: &app",
        "  image: acme/app:1",
        "  ports:",
        '    - "3000:3000"',
        "x-env: &env",
        "  env_file: .env",
        "x-build: &build",
        "  context: .",
        "  args:",
        "    NODE_ENV: development",
        "x-ports: &ports",
        '  - "8080:8080"',
        "services:",
        "  merged:",
        "    <<: *app",
        "  merged-list:",
        "    <<: [*app, *env]",
        "    ports: []",
        "  merged-build:",
        "    build:",
        "      <<: *build",
        "  aliased-build:",
        "    build: *build",
        "  aliased-ports:",
        "    image: acme/edge:1",
        "    ports: *ports",
        "  plain:",
        "    image: acme/plain:1",
        "",
      ].join("\n")
    );

    const scan = await findNativeInexpressibleComposeFields({
      repoRoot: fx.repo,
    });
    expect(scan.unreadable).toEqual([]);
    expect(
      scan.fields.map(({ service, field }) => `${service}.${field}`).sort()
    ).toEqual([
      "aliased-build.build.args",
      "aliased-ports.ports",
      "merged-build.build.args",
      "merged-list.env_file",
      "merged.ports",
    ]);

    // The same file through the CLI: refused by field, nothing written.
    const init = await hack(fx, ["init", "--auto"]);
    expect(init.exitCode).toBe(1);
    expect(init.output).toContain("E_USAGE");
    expect(init.output).toContain("services.merged.ports");
    await expectNothingWritten(fx);
  },
  SPAWN_TIMEOUT_MS
);

test("the Compose refusal groups the fields by file", () => {
  const refusal = nativeInitComposeRefusal({
    fields: [
      { file: "docker-compose.yml", service: "web", field: "ports" },
      { file: "compose.yml", service: "edge", field: "env_file" },
      { file: "docker-compose.yml", service: "db", field: "ports" },
    ],
  });
  expect(refusal.code).toBe("E_USAGE");
  expect(refusal.message).toBe(
    "hack init wrote nothing: an existing Compose file sets fields the native format cannot express. docker-compose.yml: services.web.ports, services.db.ports; compose.yml: services.edge.env_file. A native-format project could not carry those services over as written. Run hack init --compose for the Compose format. To use the native format anyway, remove those fields or move the file aside, then rerun."
  );
});

test("the next steps use the launcher the user ran", () => {
  const next = initNativeNextSteps({
    devHost: "acme-web.hack.local",
    command: (args) => ["hack-next", ...args].join(" "),
  });
  expect(next.commands).toEqual([
    "hack-next config validate",
    "hack-next up --detach",
    "hack-next open",
  ]);
  expect(next.autoCommand).toBe(
    "hack-next config validate && hack-next up --detach && hack-next open"
  );
  expect(next.routing).toBe(
    "Routes for acme-web.hack.local go through the global proxy, which must be running before hack-next up --detach; hack-next global install sets it up (needs sudo)."
  );
});

test("Native starters explain sharing and use the Native frontend", () => {
  for (const routed of [false, true]) {
    const opts = {
      backend: "native",
      devHost: "acme-web.hack.local",
      oauthAliasHost: null,
      routed,
    } as const;
    const next = initNativeNextSteps({
      ...opts,
      command: (args) => ["hack-next", ...args].join(" "),
    });
    expect(next.routing).toContain("including ignored files");
    expect(next.routing).toContain(
      "HACK_NATIVE_SHARED_SOURCE=1 hack-next up --detach"
    );
    expect(next.autoCommand).not.toContain("HACK_NATIVE_SHARED_SOURCE");
    expect(next.routing).not.toContain("global install");
    const readme = renderNativeHackFolderReadme(opts);
    expect(readme).toContain("Native HTTPS frontend");
    expect(readme).toContain("HACK_NATIVE_SHARED_SOURCE=1 hack up --detach");
    expect(readme).not.toContain("global install");
  }
});

test("the service example in the README is accepted by the config compiler", async () => {
  const readme = renderNativeHackFolderReadme({
    devHost: "acme-web.hack.local",
    oauthAliasHost: null,
  });
  expect(readme).not.toContain("OAuth");
  const block = /```json\n([\s\S]*?)\n```/.exec(readme)?.[1];
  if (!block) {
    throw new Error("README has no JSON example");
  }
  const example = JSON.parse(block) as {
    readonly services: Record<string, unknown>;
    readonly routes: { readonly http: Record<string, unknown> };
  };
  const base = JSON.parse(
    renderNativeProjectConfigJson({
      name: "acme-web",
      devHost: "acme-web.hack.local",
      oauth: { enabled: false, tld: "gy" },
      services: [
        {
          name: "web",
          role: "http",
          port: 3000,
          subdomain: "",
          workingDir: "/app",
          command: "bun run dev",
        },
      ],
    })
  ) as {
    services: Record<string, unknown>;
    routes: { http: Record<string, unknown> };
  };
  const merged = {
    ...base,
    services: { ...base.services, ...example.services },
    routes: { http: { ...base.routes.http, ...example.routes.http } },
  };
  const result = await resolveNativeConfig({
    input: new TextEncoder().encode(JSON.stringify(merged)),
    binary: COMPILER,
    requireRoutingPlanning: true,
  });
  expect(result.ok, JSON.stringify(result)).toBe(true);
});

test("the pre-write check reports the compiler's diagnostics", async () => {
  const previous = process.env.HACK_CONFIG_COMPILER_BINARY;
  process.env.HACK_CONFIG_COMPILER_BINARY = COMPILER;
  try {
    const valid = renderNativeProjectConfigJson({
      name: "acme-web",
      devHost: "acme-web.hack.local",
      oauth: { enabled: false, tld: "gy" },
      services: [
        {
          name: "web",
          role: "http",
          port: 3000,
          subdomain: "",
          workingDir: "/app",
          command: "bun run dev",
        },
      ],
    });
    await assertNativeInitConfigAccepted({ config: valid });

    const refused = JSON.stringify({ ...JSON.parse(valid), bogus: true });
    let error: unknown;
    try {
      await assertNativeInitConfigAccepted({ config: refused });
    } catch (caught: unknown) {
      error = caught;
    }
    expect(error).toBeInstanceOf(HackCliError);
    expect((error as HackCliError).code).toBe("E_CONFIG_INVALID");
    expect((error as HackCliError).message).toContain("/bogus: unknown_field");
  } finally {
    if (previous === undefined) {
      Reflect.deleteProperty(process.env, "HACK_CONFIG_COMPILER_BINARY");
    } else {
      process.env.HACK_CONFIG_COMPILER_BINARY = previous;
    }
  }
});

test("the native registration guard admits only a native hack.config.json", async () => {
  const fx = await fixture();
  await mkdir(fx.hackDir);
  const configFile = join(fx.hackDir, "hack.config.json");
  const guard = () =>
    assertNativeFormatProjectDirectory({ projectDir: fx.hackDir });
  const project = {
    projectRoot: fx.repo,
    projectDirName: ".hack" as const,
    projectDir: fx.hackDir,
    composeFile: join(fx.hackDir, "docker-compose.yml"),
    envFile: join(fx.hackDir, ".env"),
    configFile,
  };

  // No project file at all.
  await expect(guard()).rejects.toMatchObject({ code: "E_CONFIG_INVALID" });

  // A legacy config is not registered through the native family; the guard
  // refuses before the registry is read or written.
  await writeFile(configFile, '{"name":"acme-web"}\n');
  await expect(guard()).rejects.toMatchObject({ code: "E_CONFIG_INVALID" });
  await expect(
    upsertProjectRegistration({ project, inputFamily: "native" })
  ).rejects.toMatchObject({ code: "E_CONFIG_INVALID" });

  await writeFile(configFile, '{"schema_version":1,"name":"acme-web"}\n');
  await guard();
  // The default family keeps refusing a native-format directory.
  await expect(upsertProjectRegistration({ project })).rejects.toMatchObject({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
  });

  // A Compose file beside the native file is a conflict, not a native project.
  await writeFile(project.composeFile, "services: {}\n");
  await expect(guard()).rejects.toMatchObject({
    code: "E_NATIVE_PROJECT_CONFLICT",
  });
});
