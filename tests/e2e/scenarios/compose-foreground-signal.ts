import { chmod, mkdir } from "node:fs/promises";
import { join } from "node:path";
import { readLifecycleState } from "../../../src/lib/lifecycle-runtime.ts";
import { quoteShellWord } from "../../../src/lib/logs.ts";
import { assertLifecycleProcessGroupRetired } from "../../../src/lib/project-lifecycle-processes.ts";
import { readProjectRuntimeState } from "../../../src/lib/project-runtime-state.ts";
import { createMonorepoFixture } from "../fixture.ts";
import {
  bothForegroundServicesLogged,
  waitForForegroundContainers,
} from "../foreground-readiness.ts";
import {
  buildCliEnv,
  expect,
  expectExit,
  resolveCliSpawnArgs,
  runCommand,
  type Scenario,
} from "../harness.ts";
import { downBestEffort } from "./docker-shared.ts";

/** A real terminal-group interrupt must finish Compose shutdown before CLI exit. */
export const composeForegroundSignalScenario: Scenario = {
  name: "compose-foreground-signal",
  tier: "docker",
  summary: "first foreground Compose Ctrl-C stops both containers before exit",
  run: async (ctx) => {
    const info = await runCommand({
      argv: ["docker", "info"],
      cwd: ctx.tempRoot,
      timeoutMs: 30_000,
    });
    if (info.exitCode !== 0) {
      ctx.skip("docker daemon unavailable");
    }
    for (const mode of ["plain", "graceful", "forced"] as const) {
      const persistentUpBefore = mode !== "plain";
      const forced = mode === "forced";
      const cleanExit = join(ctx.tempRoot, `lifecycle-clean-exit-${mode}`);
      const writer = forced
        ? 'process.on("SIGTERM", () => {}); setInterval(() => {}, 60000)'
        : `process.on("SIGTERM", () => setTimeout(async () => { await Bun.write(${JSON.stringify(cleanExit)}, "clean"); process.exit(0); }, 1000)); setInterval(() => {}, 60000)`;
      const fixture = await createMonorepoFixture({
        parentDir: ctx.tempRoot,
        withHackConfig: true,
        lifecycle: {
          disableInternal: true,
          persistentUpBefore,
          // A cooperative writer can take time to exit after TERM. Keep that
          // interval visible so mux acknowledgement cannot masquerade as exit.
          persistentUpBeforeCommand: `bun -e ${quoteShellWord(writer)}`,
        },
      });
      const service = (name: "app" | "worker") => ({
        image: "alpine:3.20",
        command: [
          "sh",
          "-c",
          `echo foreground-ready:${name}; trap 'sleep 3; exit 0' TERM; while :; do sleep 1; done`,
        ],
        stop_grace_period: "8s",
      });
      await Bun.write(
        join(fixture.hackDir, "docker-compose.yml"),
        JSON.stringify({
          name: fixture.name,
          services: { app: service("app"), worker: service("worker") },
        })
      );
      const logPath = join(ctx.tempRoot, `${fixture.name}.stdout.log`);
      const log = Bun.file(logPath);
      const errorLog = Bun.file(
        join(ctx.tempRoot, `${fixture.name}.stderr.log`)
      );
      const cleanupEntered = join(
        ctx.tempRoot,
        `${fixture.name}.cleanup-entered`
      );
      const cleanupReleased = join(
        ctx.tempRoot,
        `${fixture.name}.cleanup-released`
      );
      const shimDir = join(ctx.tempRoot, `${fixture.name}.bin`);
      if (forced) {
        const tmux = Bun.which("tmux");
        expect({
          that: tmux !== null,
          message: "lifecycle shutdown regression requires tmux",
        });
        await mkdir(shimDir);
        const shim = join(shimDir, "tmux");
        // Both clients must reach the actual tmux teardown. Rust sends a
        // guarded operation on stdin so tmux can verify ownership atomically.
        await Bun.write(
          shim,
          `#!/bin/sh
pause_cleanup() {
  printf ready > ${quoteShellWord(cleanupEntered)}
  attempts=0
  while [ ! -f ${quoteShellWord(cleanupReleased)} ] && [ "$attempts" -lt 100 ]; do
    sleep 0.05
    attempts=$((attempts + 1))
  done
}
if [ "$1" = kill-session ]; then
  pause_cleanup
elif [ "$1" = -u ] && [ "$2" = source-file ] && [ "$3" = - ]; then
  commands=$(cat) || exit 1
  case "$commands" in
    *"{ kill-session -t "*) pause_cleanup ;;
  esac
  printf '%s\\n' "$commands" | ${quoteShellWord(tmux ?? "tmux")} "$@"
  exit $?
fi
exec ${quoteShellWord(tmux ?? "tmux")} "$@"
`
        );
        await chmod(shim, 0o700);
      }
      const child = Bun.spawn(resolveCliSpawnArgs(["up"]), {
        cwd: fixture.root,
        env: buildCliEnv({
          hackHome: ctx.hackHome,
          extra: {
            HACK_RUNTIME_BACKEND: "compose",
            ...(forced ? { PATH: `${shimDir}:${process.env.PATH}` } : {}),
          },
        }),
        detached: true,
        stdin: "ignore",
        stdout: log,
        stderr: errorLog,
      });
      const timeout = setTimeout(() => child.kill("SIGKILL"), 120_000);
      const containers = (timeoutMs = 15_000) =>
        runCommand({
          argv: [
            "docker",
            "ps",
            "--format",
            '{{.ID}}\t{{.Label "com.docker.compose.service"}}',
            "--filter",
            `label=com.docker.compose.project=${fixture.name}`,
          ],
          cwd: fixture.root,
          timeoutMs,
        });
      try {
        await expectServicesReady({
          child,
          stdout: logPath,
          stderr: errorLog.name,
        });
        await waitForForegroundContainers({
          read: containers,
          alive: () => child.exitCode === null,
        });
        const lifecycleBefore = await readLifecycleState({
          projectDir: fixture.hackDir,
        });
        const processGroup = lifecycleBefore.find(
          (entry) => entry.composeProject === fixture.name
        )?.processes[0]?.processGroupId;
        if (persistentUpBefore) {
          expect({
            that: processGroup !== undefined && processGroup > 1,
            message:
              "persistent lifecycle must publish its process group before Ctrl-C",
          });
        }
        process.kill(-child.pid, "SIGINT");
        await interruptDuringCleanup({
          enabled: forced,
          child,
          entered: cleanupEntered,
          released: cleanupReleased,
        });
        const code = await child.exited;
        if (persistentUpBefore && !forced) {
          expect({
            that: await Bun.file(cleanExit).exists(),
            message:
              "persistent lifecycle command must finish its one-second TERM handler without SIGKILL",
          });
        }
        const after = await containers();
        ctx.log(
          `lifecycle mode=${mode}; foreground exit=${code}; running project containers=${after.stdout.trim() || "none"}; output:\n${await Bun.file(logPath).text()}\n${await errorLog.text()}`
        );
        expect({
          that: code === 130,
          message: "foreground Ctrl-C must exit 130",
        });
        expectExit({
          result: after,
          codes: [0],
          message: "container inspection immediately after CLI exit",
        });
        expect({
          that: after.stdout.trim() === "",
          message:
            "first Ctrl-C must leave no project container running at CLI exit",
          result: after,
        });
        expect({
          that: !`${await Bun.file(logPath).text()}\n${await errorLog.text()}`.includes(
            "docker compose up failed"
          ),
          message: "an intentional interrupt is not a Compose startup failure",
        });
        const launches = await readProjectRuntimeState({
          projectDir: fixture.hackDir,
        });
        expect({
          that:
            launches.length === 1 &&
            launches[0]?.launchComposeBase === fixture.name,
          message: "foreground shutdown must retain the stopped stack for Down",
        });
        expect({
          that:
            (await readLifecycleState({ projectDir: fixture.hackDir }))
              .length === 0,
          message: "foreground shutdown must retire lifecycle state",
        });
        await expectLifecycleProcessGone({
          enabled: persistentUpBefore,
          processGroup,
          name: fixture.name,
          cwd: fixture.root,
        });
        const down = await ctx.cli({
          args: ["down", "--json"],
          cwd: fixture.root,
        });
        expectExit({ result: down, codes: [0], message: "Down after Ctrl-C" });
        expect({
          that:
            (await readProjectRuntimeState({ projectDir: fixture.hackDir }))
              .length === 0,
          message: "Down must retire the saved launch after removing the stack",
        });
      } finally {
        await Bun.write(cleanupReleased, "release");
        clearTimeout(timeout);
        if (child.exitCode === null) {
          child.kill("SIGKILL");
          await child.exited;
        }
        await downBestEffort({ ctx, fixture });
      }
    }
  },
};

async function expectLifecycleProcessGone(opts: {
  readonly enabled: boolean;
  readonly processGroup: number | undefined;
  readonly name: string;
  readonly cwd: string;
}): Promise<void> {
  if (opts.enabled && opts.processGroup !== undefined) {
    const session = await runCommand({
      argv: ["tmux", "has-session", "-t", `=${opts.name}--lifecycle`],
      cwd: opts.cwd,
    });
    expect({
      that: session.exitCode !== 0,
      message: "persistent lifecycle session must be gone before CLI exit",
      result: session,
    });
    let groupRetired = false;
    try {
      await assertLifecycleProcessGroupRetired({
        processGroupId: opts.processGroup,
      });
      groupRetired = true;
    } catch {
      // Capture the group below so a live member or failed census is diagnosable.
    }
    let members = "";
    if (!groupRetired) {
      const snapshot = await runCommand({
        argv: ["ps", "-axo", "pid=,ppid=,pgid=,stat=,comm="],
        cwd: opts.cwd,
        timeoutMs: 1000,
      });
      members = snapshot.stdout
        .split("\n")
        .filter(
          (row) => row.trim().split(/\s+/)[2] === String(opts.processGroup)
        )
        .join("\n");
    }
    expect({
      that: groupRetired,
      message: `persistent lifecycle command process group must be gone before CLI exit; pgid=${opts.processGroup}; members:\n${members}`,
    });
  }
}

async function interruptDuringCleanup(opts: {
  readonly enabled: boolean;
  readonly child: Bun.Subprocess;
  readonly entered: string;
  readonly released: string;
}): Promise<void> {
  if (opts.enabled) {
    const deadline = Date.now() + 15_000;
    while (
      !(await Bun.file(opts.entered).exists()) &&
      opts.child.exitCode === null &&
      Date.now() < deadline
    ) {
      await Bun.sleep(20);
    }
    expect({
      that: await Bun.file(opts.entered).exists(),
      message: "must reach lifecycle teardown after Compose exits",
    });
    // Two more group interrupts arrive while the real tmux teardown is
    // paused. They request one forced retirement after the mux returns; neither
    // may abandon ownership checks or the post-KILL confirmation.
    process.kill(-opts.child.pid, "SIGINT");
    await Bun.sleep(50);
    process.kill(-opts.child.pid, "SIGINT");
    await Bun.sleep(50);
    expect({
      that: opts.child.exitCode === null,
      message: "repeated Ctrl-C must not abort lifecycle cleanup",
    });
    await Bun.write(opts.released, "release");
  }
}

async function expectServicesReady(opts: {
  readonly child: Bun.Subprocess;
  readonly stdout: string;
  readonly stderr: string | undefined;
}): Promise<void> {
  const deadline = Date.now() + 90_000;
  let ready = false;
  let output = "";
  while (Date.now() < deadline && opts.child.exitCode === null) {
    output =
      (await Bun.file(opts.stdout).text()) +
      (opts.stderr ? await Bun.file(opts.stderr).text() : "");
    if (bothForegroundServicesLogged(output)) {
      ready = true;
      break;
    }
    await Bun.sleep(100);
  }
  expect({
    that: ready,
    message: `both services must emit logs before Ctrl-C: ${output}`,
  });
}
