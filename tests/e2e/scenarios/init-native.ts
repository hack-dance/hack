import { mkdir, readdir, realpath } from "node:fs/promises";
import { join } from "node:path";
import { isRecord } from "../../../src/lib/guards.ts";
import { openNativeComposeGenerationStore } from "../../../src/lib/native-compose-generation.ts";
import { gitInitAndCommit, randomProjectName } from "../fixture.ts";
import {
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

function envelope(result: CliResult): Record<string, unknown> {
  const value = extractJsonObject({ text: result.stdout });
  if (!(isRecord(value) && value.ok === true && isRecord(value.data))) {
    throw new Error("Expected one successful CLI envelope; values omitted");
  }
  return value.data;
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
 * `hack init --auto --native` (HACK-2854): a fresh repository gets one
 * native-format `.hack/hack.config.json` and no Compose file, the file passes
 * `hack config validate` as written, the project is registered, and the
 * project then starts, reports and stops on the Compose backend with the
 * commands init prints.
 *
 * What this does not prove: the file is edited before `up` for the hosted
 * runner. The image becomes the cached `oven/bun:1.4.4-slim` content ID with
 * `pull_policy: never` (the default init image is not cached and this
 * scenario never pulls), and the route and the `open` preference are removed
 * (the runner has no global proxy, which a routed native-format start needs,
 * and `open` without a route is refused at start). The result is the file
 * init writes for a project with no routed service. The services, commands,
 * working directory and source mount are the ones init wrote. A start of the
 * unedited file with its route is not covered here.
 */
export const initNativeComposeBackendScenario: Scenario = {
  name: "init-native-compose-backend",
  tier: "docker",
  summary:
    "hack init --auto --native writes a native-format project that validates, starts, lists and stops on the Compose backend",
  run: async (ctx) => {
    expect({
      that: resolveCliSpawnArgs([]).length === 1,
      message:
        "init --native qualification requires HACK_E2E_CLI_BIN selecting the current compiled CLI and companion compiler",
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
      message: "init --native fixture requires a Linux Docker daemon",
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
        message: `hack ${args.join(" ")} must succeed for a project written by init --native`,
      });
      return result;
    };

    // 1. init writes the native file, no Compose file, and prints the steps.
    const init = await cli(["init", "--auto", "--native", "--name", name]);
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
        "init --native must write one native-format project file with the discovered service routed at the dev host",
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
      message:
        "init --native must write no Compose file or second project file",
      result: init,
    });
    const output = `${init.stdout}\n${init.stderr}`;
    for (const step of ["config validate", "up --detach", "open"]) {
      expect({
        that: output.includes(step),
        message: `init --native next steps must name "${step}"`,
        result: init,
      });
    }

    // 2. The file validates exactly as init wrote it.
    await cli(["config", "validate"]);

    // 3. A second init refuses and changes nothing.
    const rerun = await raw(["init", "--auto", "--native", "--name", name]);
    expect({
      that:
        rerun.exitCode !== 0 && (await Bun.file(configPath).text()) === written,
      message:
        "a second init --native must refuse and leave the project file unchanged",
      result: rerun,
    });

    // 4. Registration by init is enough for the listing to name the project.
    const before = await cli(["projects", "--json"]);
    expect({
      that: listedProject({ result: before, name }) !== null,
      message: "hack projects must list the project init --native registered",
      result: before,
    });

    // Hosted-runner edits, described in the scenario comment: cached image
    // content ID, no pull, no route and no open preference. Everything else
    // stays as init wrote it.
    if (!(isRecord(config) && isRecord(config.services))) {
      throw new Error("init --native project file has no services");
    }
    const services: Record<string, unknown> = {};
    for (const [service, definition] of Object.entries(config.services)) {
      services[service] = {
        ...(isRecord(definition) ? definition : {}),
        image,
        pull_policy: "never",
      };
    }
    const { routes: _routes, open: _open, ...unrouted } = config;
    const startable = `${JSON.stringify({ ...unrouted, services }, null, 2)}\n`;
    await Bun.write(configPath, startable);
    await cli(["config", "validate"]);

    let runtime: Runtime | null = null;
    const readRuntime = async (): Promise<Runtime> => {
      const store = await openNativeComposeGenerationStore({
        projectRoot: root,
        instance: null,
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
        runtime = await readRuntime();
      }
      if (!runtime) {
        return;
      }
      // Exact owner labels only, never a daemon-wide prune.
      const recovered = await raw(["down", "--recover", "--json"]);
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
            (await owned("container", false)).length === 0,
          message: "hack down must stop the init --native project's containers",
        });
        ctx.log(
          "init --native project ran on the Compose backend: config validate, up --detach, ps, projects, down"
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
