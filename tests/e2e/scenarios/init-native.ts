import { mkdir, readdir, realpath } from "node:fs/promises";
import { join } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { isRecord } from "../../../src/lib/guards.ts";
import {
  NativeComposeNotStartedError,
  openNativeComposeGenerationStore,
} from "../../../src/lib/native-compose-generation.ts";
import { gitInitAndCommit, randomProjectName } from "../fixture.ts";
import {
  buildCliEnv,
  type CliResult,
  expect,
  expectExit,
  extractJsonObject,
  resolveCliSpawnArgs,
  runCommand,
  type Scenario,
} from "../harness.ts";
import { runWithOwnedCleanup } from "../native-compose-owned-fixture.ts";

const TIMEOUT = 180_000;
const IMAGE_ID = /^sha256:[a-f0-9]{64}$/;
const OWNER = "io.hack.native-config.owner";
const COMPOSE_PROJECT = "com.docker.compose.project";
const CONFIG_FILE = "hack.config.json";

type Runtime = {
  readonly composeProject: string;
  readonly ownerToken: string;
};

// The SDK starts closing in the background on a failed handshake. Wait for
// that same shutdown before the fixture starts recovering its containers.
class InitTransport extends StdioClientTransport {
  private closing?: Promise<void>;

  override close(): Promise<void> {
    this.closing ??= super.close();
    return this.closing;
  }
}

/** Exercise the initialized checkout through the compiled MCP server and CLI. */
async function checkMcpRoundTrip(opts: {
  readonly root: string;
  readonly hackHome: string;
  readonly name: string;
  readonly service: string;
  readonly marker: string;
  readonly log: (message: string) => void;
  readonly composeProject: string;
}): Promise<void> {
  const [command, ...args] = resolveCliSpawnArgs(["mcp", "serve"]);
  if (!command) {
    throw new Error("Expected a compiled CLI for MCP");
  }
  const client = new Client({ name: "hack-e2e-init", version: "1" });
  const transport = new InitTransport({
    command,
    args,
    cwd: opts.root,
    env: buildCliEnv({
      hackHome: opts.hackHome,
      extra: {
        HACK_MCP_COMMAND: command,
        HACK_RUNTIME_BACKEND: "compose",
        HACK_DAEMON_DISABLE_DOCKER_EVENTS: "1",
      },
    }),
    stderr: "ignore",
  });
  const call = async (tool: string, input: Record<string, unknown>) => {
    const result = await client.callTool(
      { name: `hack.project.${tool}`, arguments: input },
      undefined,
      { timeout: TIMEOUT }
    );
    const payload = result.structuredContent;
    if (result.isError || !isRecord(payload) || payload.ok !== true) {
      const exit =
        isRecord(payload) && typeof payload.exitCode === "number"
          ? payload.exitCode
          : "unavailable";
      throw new Error(
        `MCP project ${tool} failed on the initialized checkout (exit ${exit})`
      );
    }
    return payload;
  };
  await runWithOwnedCleanup({
    run: async () => {
      await client.connect(transport);
      // The earlier CLI down left no running service. MCP must start it again.
      await call("up", {});
      const status = await call("status", { projectName: opts.name });
      const ps =
        isRecord(status.data) && status.data.ok === true
          ? status.data.data
          : null;
      expect({
        that:
          isRecord(ps) &&
          ps.composeProject === opts.composeProject &&
          ps.stopped === false &&
          ps.pending === false &&
          Array.isArray(ps.services) &&
          ps.services.length === 1 &&
          isRecord(ps.services[0]) &&
          ps.services[0].service === opts.service &&
          ps.services[0].status === "running",
        message: "MCP status by registered name must find the same instance",
      });

      // Follow first so the service can finish starting before the finite read.
      const tail = await call("logs.tail", {
        repoRoot: opts.root,
        service: opts.service,
        tail: 1,
        maxEvents: 4,
        maxMs: 30_000,
      });
      const snapshot = await call("logs.snapshot", {
        path: join(opts.root, ".hack"),
        service: opts.service,
        tail: 10,
      });
      for (const payload of [tail, snapshot]) {
        const data = payload.data;
        expect({
          that:
            isRecord(data) &&
            Array.isArray(data.events) &&
            data.events.some(
              (event: unknown) =>
                isRecord(event) &&
                event.type === "log" &&
                isRecord(event.entry) &&
                event.entry.source === "compose" &&
                event.entry.project === opts.composeProject &&
                event.entry.service === opts.service &&
                event.entry.message === opts.marker
            ),
          message: "MCP must return the initialized service's own log marker",
        });
      }
      expect({
        that:
          isRecord(tail.data) &&
          tail.data.stop_reason === "max_events" &&
          isRecord(tail.data.cutoff) &&
          tail.data.cutoff.bound === "events" &&
          tail.data.cutoff.limit === 4 &&
          Array.isArray(tail.data.events) &&
          tail.data.events.filter(
            (event: unknown) => isRecord(event) && event.type === "log"
          ).length === 4 &&
          isRecord(snapshot.data) &&
          snapshot.data.cutoff === null &&
          snapshot.exitCode === 0,
        message: "MCP tail must reach its event limit and snapshot must finish",
      });
    },
    cleanup: async () => {
      await Promise.all([client.close(), transport.close()]);
    },
    secondaryFailure: () => opts.log("MCP transport cleanup also failed"),
  });
}

function envelope(result: CliResult): Record<string, unknown> {
  const value = extractJsonObject({ text: result.stdout });
  if (!(isRecord(value) && value.ok === true && isRecord(value.data))) {
    throw new Error("Expected one successful CLI envelope; values omitted");
  }
  return value.data;
}

/** Inspect the running container independently of the CLI's saved state. */
async function checkNoIngress(opts: {
  readonly ids: readonly string[];
  readonly service: string;
  readonly docker: (args: readonly string[]) => Promise<string>;
}): Promise<void> {
  const [id] = opts.ids;
  if (!id || opts.ids.length !== 1) {
    throw new Error("Expected one running container for the unrouted service");
  }
  const inspect = async (field: string): Promise<unknown> =>
    JSON.parse(
      await opts.docker([
        "inspect",
        "--type",
        "container",
        "--format",
        `{{json .${field}}}`,
        id,
      ])
    );
  const labels = await inspect("Config.Labels");
  const networks = await inspect("NetworkSettings.Networks");
  expect({
    that:
      isRecord(labels) &&
      labels["com.docker.compose.service"] === opts.service &&
      !Object.keys(labels).some((key) => key.startsWith("caddy")) &&
      isRecord(networks) &&
      Object.keys(networks).length > 0 &&
      !Object.hasOwn(networks, "hack-dev"),
    message:
      "A saved open preference alone must not attach the service to ingress",
  });
}

function checkNoAddress(
  result: CliResult,
  reason: "not_started" | "no_http_route"
): void {
  const value = extractJsonObject({ text: result.stdout });
  expect({
    that:
      result.exitCode === 1 &&
      isRecord(value) &&
      value.ok === false &&
      isRecord(value.error) &&
      value.error.code ===
        (reason === "not_started"
          ? "E_CONFIG_INVALID"
          : "E_NATIVE_PROJECT_UNSUPPORTED") &&
      isRecord(value.error.detail) &&
      value.error.detail.reason === reason &&
      !Object.hasOwn(value, "url") &&
      !result.stdout.includes("https://"),
    message: `Opening this instance must report ${reason}`,
    result,
  });
}

/** The registered project's row in `hack projects --json`, or null. */
function listedProject(opts: {
  readonly result: CliResult;
  readonly name: string;
}): Record<string, unknown> | null {
  const value = extractJsonObject({ text: opts.result.stdout });
  const projects =
    isRecord(value) && Array.isArray(value.projects) ? value.projects : [];
  return (
    projects.find(
      (project): project is Record<string, unknown> =>
        isRecord(project) && project.name === opts.name
    ) ?? null
  );
}

/**
 * `hack init --auto` (HACK-2854 / HACK-3074): a fresh repository gets one
 * native-format `.hack/hack.config.json` and no Compose file by default, the
 * file passes `hack config validate` as written, the project is registered,
 * and the project then starts, reports and stops on the Compose backend with
 * the commands init prints.
 *
 * What this does not prove: the file is edited before `up` for the hosted
 * runner. The image becomes the cached `oven/bun:1.4.4-slim` content ID with
 * `pull_policy: never` (the default init image is not cached and this
 * scenario never pulls), and the route is removed (the runner has no global
 * proxy, which a routed native-format start needs). The result is the file
 * init writes for a project with no routed service. The services, commands,
 * working directory and source mount are the ones init wrote. A start of the
 * unedited file with its route is not covered here.
 */
export const initNativeComposeBackendScenario: Scenario = {
  name: "init-native-compose-backend",
  tier: "docker",
  summary:
    "hack init --auto writes a native-format project by default that validates, starts, lists and stops on the Compose backend",
  run: async (ctx) => {
    expect({
      that: resolveCliSpawnArgs([]).length === 1,
      message:
        "init-native qualification requires HACK_E2E_CLI_BIN selecting the current compiled CLI and companion compiler",
    });
    const docker = async (args: readonly string[]): Promise<string> => {
      const result = await runCommand({
        argv: ["docker", ...args],
        cwd: ctx.tempRoot,
        timeoutMs: TIMEOUT,
      });
      expectExit({
        result,
        codes: [0],
        message: `Docker ${args[0]} must succeed`,
      });
      return result.stdout.trim();
    };
    expect({
      that: (await docker(["info", "--format", "{{.OSType}}"])) === "linux",
      message: "init-native fixture requires a Linux Docker daemon",
    });
    const image = await docker([
      "image",
      "inspect",
      "oven/bun:1.4.4-slim",
      "--format",
      "{{.Id}}",
    ]);
    expect({
      that: IMAGE_ID.test(image),
      message:
        "oven/bun:1.4.4-slim must already be cached; this scenario never pulls images",
    });

    // One package with a dev script: init discovers exactly one service.
    const name = randomProjectName();
    const parent = await realpath(ctx.tempRoot);
    const root = join(parent, name);
    await mkdir(root, { mode: 0o755 });
    await Bun.write(
      join(root, "package.json"),
      `${JSON.stringify({ name, private: true, scripts: { dev: "bun index.ts" } }, null, 2)}\n`
    );
    await Bun.write(
      join(root, "index.ts"),
      'Bun.serve({ hostname: "0.0.0.0", port: 3000, fetch: () => new Response("ok") });\n'
    );
    await Bun.write(join(root, ".gitignore"), ".hack/.internal/\n");
    await gitInitAndCommit({ root });
    const hackDir = join(root, ".hack");
    const configPath = join(hackDir, CONFIG_FILE);

    const raw = (args: readonly string[]): Promise<CliResult> =>
      ctx.cli({
        args,
        cwd: root,
        timeoutMs: TIMEOUT,
        env: {
          HACK_RUNTIME_BACKEND: "compose",
          HACK_DAEMON_DISABLE_DOCKER_EVENTS: "1",
        },
      });
    const cli = async (args: readonly string[]): Promise<CliResult> => {
      const result = await raw(args);
      expectExit({
        result,
        codes: [0],
        message: `hack ${args.join(" ")} must succeed for a project written by default init`,
      });
      return result;
    };

    // 1. Default init writes the native file, no Compose file, and prints the steps.
    const init = await cli(["init", "--auto", "--name", name]);
    const written = await Bun.file(configPath).text();
    const config: unknown = JSON.parse(written);
    expect({
      that:
        isRecord(config) &&
        config.schema_version === 1 &&
        config.name === name &&
        isRecord(config.services) &&
        Object.keys(config.services).length === 1 &&
        isRecord(config.routes) &&
        isRecord(config.routes.http) &&
        Object.values(config.routes.http).some(
          (route) => isRecord(route) && route.hostname === "project"
        ),
      message:
        "default init must write one native-format project file with the discovered service routed at the dev host",
      result: init,
    });
    const entries = await readdir(hackDir);
    expect({
      that:
        !(
          entries.includes("docker-compose.yml") ||
          entries.includes("hack.project.json")
        ) &&
        entries.includes("README.md") &&
        entries.includes(".gitignore"),
      message: "default init must write no Compose file or second project file",
      result: init,
    });
    const output = `${init.stdout}\n${init.stderr}`;
    for (const step of ["config validate", "up --detach", "open"]) {
      expect({
        that: output.includes(step),
        message: `default init next steps must name "${step}"`,
        result: init,
      });
    }

    // 2. The file validates exactly as init wrote it.
    await cli(["config", "validate"]);

    // 3. A second init refuses and changes nothing.
    const rerun = await raw(["init", "--auto", "--name", name]);
    expect({
      that:
        rerun.exitCode !== 0 && (await Bun.file(configPath).text()) === written,
      message:
        "a second default init must refuse and leave the project file unchanged",
      result: rerun,
    });

    // 4. Registration by init is enough for the listing to name the project.
    const before = await cli(["projects", "--json"]);
    expect({
      that: listedProject({ result: before, name }) !== null,
      message: "hack projects must list the project default init registered",
      result: before,
    });

    // Hosted-runner edits, described in the scenario comment: cached image
    // content ID, no pull, and no route. Everything else stays as init wrote it.
    if (!(isRecord(config) && isRecord(config.services))) {
      throw new Error("default init project file has no services");
    }
    const services: Record<string, unknown> = {};
    for (const [service, definition] of Object.entries(config.services)) {
      services[service] = {
        ...(isRecord(definition) ? definition : {}),
        image,
        pull_policy: "never",
      };
    }
    const { routes: _routes, ...unrouted } = config;
    const startable = `${JSON.stringify({ ...unrouted, services }, null, 2)}\n`;
    await Bun.write(configPath, startable);
    await cli(["config", "validate"]);

    let runtime: Runtime | null = null;
    let instance: string | null = null;
    const readRuntime = async (): Promise<Runtime> => {
      const store = await openNativeComposeGenerationStore({
        projectRoot: root,
        instance,
        mode: "saved",
      });
      try {
        return {
          composeProject: store.identity.composeProject,
          ownerToken: store.identity.ownerToken,
        };
      } finally {
        await store.close();
      }
    };
    const owned = async (
      kind: "container" | "network",
      all: boolean
    ): Promise<string[]> => {
      if (!runtime) {
        return [];
      }
      const out = await docker(
        kind === "container"
          ? [
              "ps",
              ...(all ? ["--all"] : []),
              "--filter",
              `label=${COMPOSE_PROJECT}=${runtime.composeProject}`,
              "--filter",
              `label=${OWNER}=${runtime.ownerToken}`,
              "--format",
              "{{.ID}}",
            ]
          : [
              "network",
              "ls",
              "--filter",
              `label=${OWNER}=${runtime.ownerToken}`,
              "--format",
              "{{.ID}}",
            ]
      );
      return out ? out.split("\n") : [];
    };
    const cleanupRuntime = async (): Promise<void> => {
      // `up` can create owned resources and still fail before `runtime` is
      // set; the saved store identity still names them.
      if (
        !runtime &&
        (await Bun.file(
          join(hackDir, ".internal/native-compose/.gitignore")
        ).exists())
      ) {
        try {
          runtime = await readRuntime();
        } catch (error: unknown) {
          // The base store can exist before the fresh branch ever starts.
          if (
            error instanceof NativeComposeNotStartedError &&
            instance !== null
          ) {
            return;
          }
          throw error;
        }
      }
      if (!runtime) {
        return;
      }
      // Exact owner labels only, never a daemon-wide prune.
      const selected = instance ? ["--branch", instance] : [];
      const recovered = await raw(["down", ...selected, "--recover", "--json"]);
      expectExit({
        result: recovered,
        codes: [0],
        message: "Fixture cleanup must stop retained native ownership",
      });
      for (const id of await owned("container", true)) {
        await docker(["container", "rm", "--force", id]);
      }
      for (const id of await owned("network", true)) {
        await docker(["network", "rm", id]);
      }
      expect({
        that:
          (await owned("container", true)).length === 0 &&
          (await owned("network", true)).length === 0,
        message:
          "init --native cleanup must leave no owned containers or networks",
      });
    };

    await runWithOwnedCleanup({
      run: async () => {
        // 5. The commands init printed: up --detach, then ps.
        const up = envelope(await cli(["up", "--detach", "--json"]));
        runtime = await readRuntime();
        expect({
          that:
            up.status === "ready" &&
            up.composeProject === runtime.composeProject,
          message:
            "hack up --detach must reach ready for the project init --native wrote",
        });

        const ps = envelope(await cli(["ps", "--json"]));
        const reported = Array.isArray(ps.services) ? ps.services : [];
        expect({
          that:
            ps.stopped === false &&
            ps.pending === false &&
            reported.length === 1 &&
            isRecord(reported[0]) &&
            reported[0].service === Object.keys(services)[0] &&
            reported[0].status === "running",
          message: "hack ps must report the init --native service running",
        });
        expect({
          that: (await owned("container", false)).length === 1,
          message: "Exactly one owned container must run for the service",
        });

        // 6. HACK-3022: the listing reports the running project from the
        // instance `hack ps` reads: its services, state and Compose project.
        const during = await cli(["projects", "--json"]);
        const row = listedProject({ result: during, name });
        if (!row) {
          expect({
            that: false,
            message:
              "hack projects must list the running init --native project",
            result: during,
          });
          return;
        }
        const service = Object.keys(services)[0];
        const listed = Array.isArray(row.services) ? row.services : [];
        expect({
          that:
            row.status === "running" &&
            row.runtime_status === "running" &&
            row.state === "running" &&
            row.backend === "compose" &&
            row.compose_project === runtime.composeProject &&
            !Object.hasOwn(row, "input_diagnostic") &&
            JSON.stringify(row.defined_services) ===
              JSON.stringify([service]) &&
            listed.length === 1 &&
            isRecord(listed[0]) &&
            listed[0].name === service &&
            listed[0].state === "running",
          message:
            "hack projects --json must report the running init --native project's service and state",
          result: during,
        });

        expect({
          that:
            !(await readdir(hackDir)).includes("docker-compose.yml") &&
            (await Bun.file(configPath).text()) === startable,
          message:
            "The Compose backend must not write a Compose file or change the project file",
        });

        const down = envelope(await cli(["down", "--json"]));
        expect({
          that:
            down.status === "stopped" &&
            (await owned("container", true)).length === 0,
          message: "hack down must stop the init --native project's containers",
        });
        if (!service) {
          throw new Error("Missing initialized service");
        }
        const composeProject = runtime.composeProject;
        // Only the second boot can emit this marker, after opening the listener.
        const marker = `mcp-${name}`;
        await Bun.write(
          join(root, "index.ts"),
          'Bun.serve({ hostname: "0.0.0.0", port: 3000, fetch: () => new Response("ok") });\n' +
            `const log = () => console.log(${JSON.stringify(marker)});\n` +
            "log();\nsetInterval(log, 500);\n"
        );
        runtime = null;
        await checkMcpRoundTrip({
          root,
          hackHome: ctx.hackHome,
          name,
          service,
          marker,
          log: ctx.log,
          composeProject,
        });
        runtime = await readRuntime();
        expect({
          that:
            runtime.composeProject === composeProject &&
            (await owned("container", false)).length === 1 &&
            !(await readdir(hackDir)).includes("docker-compose.yml") &&
            (await Bun.file(configPath).text()) === startable,
          message: "MCP must start exactly the initialized service on Compose",
        });
        const stopped = envelope(await cli(["down", "--json"]));
        expect({
          that:
            stopped.status === "stopped" &&
            (await owned("container", true)).length === 0 &&
            (await owned("network", true)).length === 0,
          message: "CLI down must stop the MCP-started service",
        });
        // 7. Keep a preference after removing the last route. No proxy runs here.
        const preferenceOnly = `${JSON.stringify({ ...unrouted, services, open: { prefer: "auto" } }, null, 2)}\n`;
        await Bun.write(configPath, preferenceOnly);
        await cli(["config", "validate"]);
        runtime = null;
        // A stopped instance retains its last generation. Start a fresh branch
        // so run cannot satisfy the check by reusing the preceding generation.
        instance = "preference-only";
        const branch = ["--branch", instance];
        checkNoAddress(await raw(["open", ...branch, "--json"]), "not_started");
        const oneOff = await cli([
          "run",
          ...branch,
          service,
          "--",
          "bun",
          "--version",
        ]);
        runtime = await readRuntime();
        const branchProject = runtime.composeProject;
        expect({
          that:
            oneOff.stdout.trim() === "1.4.4" &&
            branchProject !== composeProject &&
            (await owned("container", true)).length === 0,
          message:
            "A cold one-off without routes must run and remove its container",
          result: oneOff,
        });
        const started = envelope(
          await cli(["up", ...branch, "--detach", "--json"])
        );
        runtime = await readRuntime();
        const ids = await owned("container", false);
        expect({
          that:
            started.status === "ready" &&
            started.composeProject === branchProject &&
            runtime.composeProject === branchProject,
          message: "An open preference without routes must allow startup",
        });
        await checkNoIngress({ ids, service, docker });
        checkNoAddress(
          await raw(["open", ...branch, "--json"]),
          "no_http_route"
        );
        const repeated = envelope(
          await cli(["up", ...branch, "--detach", "--json"])
        );
        expect({
          that:
            repeated.status === "ready" &&
            repeated.composeProject === branchProject &&
            JSON.stringify(await owned("container", true)) ===
              JSON.stringify(ids) &&
            !(await readdir(hackDir)).includes("docker-compose.yml") &&
            (await Bun.file(configPath).text()) === preferenceOnly,
          message:
            "Repeating up must reuse the same unrouted service without changing its config",
        });
        const final = envelope(await cli(["down", ...branch, "--json"]));
        expect({
          that:
            final.status === "stopped" &&
            (await owned("container", true)).length === 0 &&
            (await owned("network", true)).length === 0,
          message:
            "The unrouted service must stop without leaving owned resources",
        });
        ctx.log(
          "Default init passed CLI and MCP checks, then cold run, up, open refusal, repeated up and down with a preference but no routes"
        );
      },
      cleanup: async () => {
        try {
          await cleanupRuntime();
        } catch (error: unknown) {
          // Keep the source and ownership store for explicit recovery.
          ctx.retainFixtures("init --native owner cleanup is incomplete");
          throw error;
        }
      },
      secondaryFailure: () =>
        ctx.log(
          "init --native cleanup also failed; owned fixture retained for explicit recovery"
        ),
    });
  },
};
