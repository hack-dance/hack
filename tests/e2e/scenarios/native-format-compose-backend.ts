import { mkdir, readdir, realpath } from "node:fs/promises";
import { join } from "node:path";
import type { Project } from "../../../packages/config-compiler/generated/native-config.ts";
import { isRecord } from "../../../src/lib/guards.ts";
import { openNativeComposeGenerationStore } from "../../../src/lib/native-compose-generation.ts";
import { createMonorepoFixture } from "../fixture.ts";
import {
  type CliResult,
  expect,
  expectExit,
  resolveCliSpawnArgs,
  runCommand,
  type Scenario,
} from "../harness.ts";
import { runWithOwnedCleanup } from "../native-compose-owned-fixture.ts";

const TIMEOUT = 180_000;
const IMAGE_ID = /^sha256:[a-f0-9]{64}$/;
const TOKEN = /^[a-f0-9]{32}$/;
const OWNER = "io.hack.native-config.owner";
const WORKLOAD = "io.hack.native-config.workload";
const COMPOSE_PROJECT = "com.docker.compose.project";
const COMPOSE_SERVICE = "com.docker.compose.service";
const NATIVE_FILES = ["hack.project.json", "hack.config.json"] as const;
const STARTED_LINE = /^no address {2}up in \S+ · compose$/m;
const RESTARTED_LINE = /^no address {2}restarted in \S+ · compose$/m;
const STOPPED_LINE = /services\s+stopped · \S+/;
type NativeFile = (typeof NATIVE_FILES)[number];

type Runtime = {
  readonly composeProject: string;
  readonly ownerToken: string;
};

/** One long-running service with an exec readiness probe: no ports, storage, env or routes. */
function authored(opts: { readonly name: string; readonly image: string }) {
  const project: Project = {
    schema_version: 1,
    name: opts.name,
    services: {
      web: {
        image: opts.image,
        pull_policy: "never",
        init: true,
        restart: { kind: "no" },
        command: {
          exec: [
            "bun",
            "-e",
            'Bun.serve({ hostname: "0.0.0.0", port: 3000, fetch: () => new Response("ok") });',
          ],
        },
        readiness: {
          kind: "exec",
          command: {
            exec: [
              "bun",
              "-e",
              'const r = await fetch("http://127.0.0.1:3000/"); process.exit(r.ok ? 0 : 1)',
            ],
          },
          interval: "1s",
          timeout: "5s",
          retries: 30,
        },
      },
    },
  };
  return project;
}

function envelope(result: CliResult): Record<string, unknown> {
  let value: unknown;
  try {
    value = JSON.parse(result.stdout);
  } catch {
    throw new Error("Expected one JSON CLI envelope; values omitted");
  }
  if (!(isRecord(value) && value.ok === true && isRecord(value.data))) {
    throw new Error("Expected one successful CLI envelope; values omitted");
  }
  return value.data;
}

/**
 * Premise for one native config file in every project: the Compose backend
 * runs a project authored only in the native format, from either native file
 * name (`hack.config.json` is native by its `schema_version`). Hack generates
 * the Compose document privately; the project directory never gains a Compose
 * file or a second project file, and the authored bytes never change. Native
 * VM execution is qualified separately on macOS.
 */
function nativeFormatScenario(nativeFile: NativeFile): Scenario {
  return {
    name:
      nativeFile === "hack.project.json"
        ? "native-format-compose-backend"
        : "native-format-compose-backend-config",
    tier: "docker",
    summary: `native-format .hack/${nativeFile} starts, reports and stops on the Compose backend`,
    run: async (ctx) => {
      expect({
        that: resolveCliSpawnArgs([]).length === 1,
        message:
          "Native format qualification requires HACK_E2E_CLI_BIN selecting the current compiled CLI and companion compiler",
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
        message: "Native format fixture requires a Linux Docker daemon",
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

      const created = await createMonorepoFixture({
        parentDir: ctx.tempRoot,
        withHackConfig: false,
      });
      const root = await realpath(created.root);
      const hackDir = join(root, ".hack");
      await mkdir(hackDir);
      const authoredText = `${JSON.stringify(authored({ name: created.name, image }), null, 2)}\n`;
      const authoredPath = join(hackDir, nativeFile);
      await Bun.write(authoredPath, authoredText);
      const onlyAuthoredFile = async (): Promise<boolean> => {
        const entries = (await readdir(hackDir)).filter(
          (name) => name !== ".internal" && name !== ".gitignore"
        );
        return (
          entries.length === 1 &&
          entries[0] === nativeFile &&
          (await Bun.file(authoredPath).text()) === authoredText
        );
      };
      expect({
        that: await onlyAuthoredFile(),
        message: "Fixture must contain only the native authored file",
      });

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
          message: `Native-format hack ${args[0]} must succeed on the Compose backend`,
        });
        return result;
      };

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
      const containers = async (opts: {
        readonly all: boolean;
      }): Promise<string[]> => {
        if (!runtime) {
          return [];
        }
        const out = await docker([
          "ps",
          ...(opts.all ? ["--all"] : []),
          "--filter",
          `label=${COMPOSE_PROJECT}=${runtime.composeProject}`,
          "--filter",
          `label=${OWNER}=${runtime.ownerToken}`,
          "--format",
          "{{.ID}}",
        ]);
        return out ? out.split("\n") : [];
      };
      const networks = async (): Promise<string[]> => {
        if (!runtime) {
          return [];
        }
        const out = await docker([
          "network",
          "ls",
          "--filter",
          `label=${OWNER}=${runtime.ownerToken}`,
          "--format",
          "{{.ID}}",
        ]);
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
        for (const id of await containers({ all: true })) {
          await docker(["container", "rm", "--force", id]);
        }
        for (const id of await networks()) {
          await docker(["network", "rm", id]);
        }
        expect({
          that:
            (await containers({ all: true })).length === 0 &&
            (await networks()).length === 0,
          message:
            "Native format cleanup must leave no owned containers or networks",
        });
      };

      await runWithOwnedCleanup({
        run: async () => {
          const up = envelope(await cli(["up", "--detach", "--json"]));
          runtime = await readRuntime();
          expect({
            that:
              up.status === "ready" &&
              up.composeProject === runtime.composeProject &&
              TOKEN.test(runtime.ownerToken),
            message:
              "hack up must reach ready for a native-format project on the Compose backend",
          });

          const ps = envelope(await cli(["ps", "--json"]));
          const services = Array.isArray(ps.services) ? ps.services : [];
          expect({
            that:
              ps.stopped === false &&
              ps.pending === false &&
              services.length === 1 &&
              isRecord(services[0]) &&
              services[0].service === "web" &&
              services[0].status === "running",
            message: "hack ps must report the native service running",
          });

          const running = await containers({ all: false });
          expect({
            that: running.length === 1,
            message:
              "Exactly one owned container must run for the native service",
          });
          const labels: unknown = JSON.parse(
            await docker([
              "container",
              "inspect",
              running[0] ?? "",
              "--format",
              "{{json .Config.Labels}}",
            ])
          );
          expect({
            that:
              isRecord(labels) &&
              labels[COMPOSE_SERVICE] === "web" &&
              labels[WORKLOAD] === "service",
            message:
              "The running container must be the native service from the generated Compose document",
          });
          expect({
            that: await onlyAuthoredFile(),
            message:
              "The Compose backend must not write a Compose or second project file, or change the authored file",
          });

          const down = envelope(await cli(["down", "--json"]));
          expect({
            that:
              down.status === "stopped" &&
              (await containers({ all: false })).length === 0,
            message: "hack down must stop the native project's containers",
          });

          // Without --json each lifecycle command ends with one closing line.
          const started = await cli(["up", "--detach"]);
          const restarted = await cli(["restart"]);
          const stopped = await cli(["down"]);
          expect({
            that:
              STARTED_LINE.test(started.stdout) &&
              RESTARTED_LINE.test(restarted.stdout) &&
              STOPPED_LINE.test(stopped.stdout) &&
              (await containers({ all: true })).length === 0,
            message: `up --detach, restart and down must each end with their closing line; got:\n${started.stdout}\n${restarted.stdout}\n${stopped.stdout}`,
          });
          ctx.log(
            `native-format .hack/${nativeFile} ran on the Compose backend: up, ps, down, then up, restart, down as text`
          );
        },
        cleanup: async () => {
          try {
            await cleanupRuntime();
          } catch (error: unknown) {
            // Keep the source and ownership store for explicit recovery.
            ctx.retainFixtures("Native format owner cleanup is incomplete");
            throw error;
          }
        },
        secondaryFailure: () =>
          ctx.log(
            "Native format cleanup also failed; owned fixture retained for explicit recovery"
          ),
      });
    },
  };
}

export const nativeFormatComposeBackendScenario =
  nativeFormatScenario("hack.project.json");
export const nativeFormatComposeBackendConfigScenario =
  nativeFormatScenario("hack.config.json");
