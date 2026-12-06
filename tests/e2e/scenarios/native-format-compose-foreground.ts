import { mkdir, realpath } from "node:fs/promises";
import { join, resolve } from "node:path";
import type { Project } from "../../../packages/config-compiler/generated/native-config.ts";
import { isRecord } from "../../../src/lib/guards.ts";
import { openNativeComposeGenerationStore } from "../../../src/lib/native-compose-generation.ts";
import { createMonorepoFixture } from "../fixture.ts";
import {
  buildCliEnv,
  expect,
  expectExit,
  resolveCliSpawnArgs,
  runCommand,
  type Scenario,
} from "../harness.ts";
import { runWithOwnedCleanup } from "../native-compose-owned-fixture.ts";

const TIMEOUT = 180_000;
const IMAGE_ID = /^sha256:[a-f0-9]{64}$/;
const OWNER = "io.hack.native-config.owner";
const STARTED_LINE = /up in \d/;
const STOPPED_LINE = /services\s+stopped/;
const READY_LOG = "foreground-ready";
const ENV = {
  HACK_RUNTIME_BACKEND: "compose",
  HACK_DAEMON_DISABLE_DOCKER_EVENTS: "1",
} as const;

const TERMINAL_FIXTURE = resolve(
  import.meta.dir,
  "../../fixtures/terminal-interrupt-pty.py"
);

/**
 * Plain `hack up` for a native-format project on the Compose backend: it
 * starts the project, prints the started line, follows logs, and one
 * interrupt stops the project (containers and network removed) before the CLI
 * exits 130. Checked twice: with a signal sent to the CLI's process group
 * (no terminal), and with Ctrl-C typed into a real terminal, where the log
 * follower holds the terminal's foreground and the CLI itself gets no signal.
 */
export const nativeFormatComposeForegroundScenario: Scenario = {
  name: "native-format-compose-foreground",
  tier: "docker",
  summary:
    "native-format foreground hack up follows logs and Ctrl-C stops the project",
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
    const project: Project = {
      schema_version: 1,
      name: created.name,
      services: {
        web: {
          image,
          pull_policy: "never",
          init: true,
          restart: { kind: "no" },
          command: {
            exec: [
              "bun",
              "-e",
              `console.log(${JSON.stringify(READY_LOG)}); setInterval(() => console.log("tick"), 1000);`,
            ],
          },
        },
      },
    };
    await Bun.write(
      join(hackDir, "hack.config.json"),
      `${JSON.stringify(project, null, 2)}\n`
    );

    const ownerToken = async (): Promise<string | null> => {
      if (
        !(await Bun.file(
          join(hackDir, ".internal/native-compose/.gitignore")
        ).exists())
      ) {
        return null;
      }
      const store = await openNativeComposeGenerationStore({
        projectRoot: root,
        instance: null,
        mode: "saved",
      });
      try {
        return store.identity.ownerToken;
      } finally {
        await store.close();
      }
    };
    const owned = async (
      kind: "container" | "network",
      token: string
    ): Promise<string[]> => {
      const out = await docker([
        kind,
        "ls",
        ...(kind === "container" ? ["--all"] : []),
        "--filter",
        `label=${OWNER}=${token}`,
        "--format",
        "{{.ID}}",
      ]);
      return out ? out.split("\n") : [];
    };

    const stdoutPath = join(ctx.tempRoot, `${created.name}.stdout.log`);
    const stderrPath = join(ctx.tempRoot, `${created.name}.stderr.log`);
    const output = async (): Promise<{ stdout: string; stderr: string }> => ({
      stdout: await Bun.file(stdoutPath).text(),
      stderr: await Bun.file(stderrPath).text(),
    });
    const child = Bun.spawn(resolveCliSpawnArgs(["up"]), {
      cwd: root,
      env: buildCliEnv({ hackHome: ctx.hackHome, extra: ENV }),
      // Its own process group, so the interrupt below reaches it the way a
      // terminal's Ctrl-C does and never reaches this runner.
      detached: true,
      stdin: "ignore",
      stdout: Bun.file(stdoutPath),
      stderr: Bun.file(stderrPath),
    });
    const watchdog = setTimeout(() => child.kill("SIGKILL"), 240_000);

    await runWithOwnedCleanup({
      run: async () => {
        const deadline = Date.now() + TIMEOUT;
        let following = false;
        while (Date.now() < deadline && child.exitCode === null) {
          const { stdout } = await output();
          if (STARTED_LINE.test(stdout) && stdout.includes(READY_LOG)) {
            following = true;
            break;
          }
          await Bun.sleep(100);
        }
        const before = await output();
        expect({
          that: following,
          message: `foreground hack up must print the started line and then follow service logs; exit=${child.exitCode}; output:\n${before.stdout}\n${before.stderr}`,
        });
        expect({
          that:
            before.stdout.search(STARTED_LINE) <
            before.stdout.indexOf(READY_LOG),
          message: "the started line must come before the followed logs",
        });
        const token = await ownerToken();
        expect({
          that:
            token !== null && (await owned("container", token)).length === 1,
          message: "exactly one owned container must run while logs follow",
        });

        process.kill(-child.pid, "SIGINT");
        const code = await child.exited;
        const after = await output();
        ctx.log(
          `foreground exit=${code}; output:\n${after.stdout}\n${after.stderr}`
        );
        expect({
          that: code === 130,
          message: "foreground Ctrl-C must exit 130",
        });
        expect({
          that: STOPPED_LINE.test(after.stdout),
          message: "the stop must print the stopped line",
        });
        expect({
          that:
            token !== null &&
            (await owned("container", token)).length === 0 &&
            (await owned("network", token)).length === 0,
          message:
            "one Ctrl-C must leave no owned container or network at CLI exit",
        });
        const assertStopped = async (how: string): Promise<void> => {
          const ps = await ctx.cli({
            args: ["ps", "--json"],
            cwd: root,
            timeoutMs: TIMEOUT,
            env: ENV,
          });
          expectExit({ result: ps, codes: [0], message: `ps after ${how}` });
          const envelope: unknown = JSON.parse(ps.stdout);
          expect({
            that:
              isRecord(envelope) &&
              isRecord(envelope.data) &&
              envelope.data.stopped === true,
            message: `hack ps must report the project stopped after ${how}`,
            result: ps,
          });
        };
        await assertStopped("the interrupt signal");

        // The same command as the foreground job of a real terminal.
        expect({
          that: Bun.which("python3") !== null,
          message: "the terminal pass needs python3 for its pseudo-terminal",
        });
        const terminal = await runCommand({
          argv: [
            "python3",
            TERMINAL_FIXTURE,
            `output:${READY_LOG}`,
            "200",
            ...resolveCliSpawnArgs(["up"]),
          ],
          cwd: root,
          env: buildCliEnv({ hackHome: ctx.hackHome, extra: ENV }),
          timeoutMs: 240_000,
        });
        expectExit({
          result: terminal,
          codes: [0],
          message: "the terminal fixture must report an outcome",
        });
        const typed: unknown = JSON.parse(terminal.stdout);
        const shown =
          isRecord(typed) && typeof typed.output === "string"
            ? typed.output
            : "";
        ctx.log(`terminal pass: ${terminal.stdout}`);
        expect({
          that: isRecord(typed) && typed.pressed === true,
          message: "Ctrl-C must be typed once the followed logs appear",
        });
        expect({
          that: shown.search(STARTED_LINE) < shown.indexOf(READY_LOG),
          message:
            "in a terminal the started line must come before the followed logs",
        });
        expect({
          that: isRecord(typed) && typed.exit === 130,
          message: "Ctrl-C typed into the terminal must exit 130",
        });
        expect({
          that: STOPPED_LINE.test(shown),
          message: "Ctrl-C typed into the terminal must print the stopped line",
        });
        expect({
          that:
            token !== null &&
            (await owned("container", token)).length === 0 &&
            (await owned("network", token)).length === 0,
          message:
            "Ctrl-C typed into the terminal must leave no owned container or network",
        });
        await assertStopped("Ctrl-C in a terminal");
      },
      cleanup: async () => {
        clearTimeout(watchdog);
        if (child.exitCode === null) {
          child.kill("SIGKILL");
          await child.exited;
        }
        try {
          const token = await ownerToken();
          if (token === null) {
            return;
          }
          // Exact owner labels only, never a daemon-wide prune.
          const recovered = await ctx.cli({
            args: ["down", "--recover", "--json"],
            cwd: root,
            timeoutMs: TIMEOUT,
            env: ENV,
          });
          expectExit({
            result: recovered,
            codes: [0],
            message: "Fixture cleanup must stop retained native ownership",
          });
          for (const id of await owned("container", token)) {
            await docker(["container", "rm", "--force", id]);
          }
          for (const id of await owned("network", token)) {
            await docker(["network", "rm", id]);
          }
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
