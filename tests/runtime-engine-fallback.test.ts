import { afterEach, expect, spyOn, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { CLI_SPEC } from "../src/cli/spec.ts";
import { resolveTargetComposeProjectReadOnly } from "../src/commands/project.ts";
import { HackCliError } from "../src/lib/cli-result.ts";
import { dockerDaemonIdentityFingerprint } from "../src/lib/docker-helper-environment.ts";
import * as adoptionGeneration from "../src/lib/native-compose-adoption-generation.ts";
import * as adoptionMarker from "../src/lib/native-compose-adoption-marker.ts";
import { expectedNativeComposeProject } from "../src/lib/native-compose-generation.ts";
import { upsertProjectRuntimeStateEntry } from "../src/lib/project-runtime-state.ts";
import type { EngineSelection } from "../src/lib/runtime-engine.ts";
import {
  COMPOSE_RUNNING_DOWN_NOTICE,
  COMPOSE_RUNNING_RESTART_NOTICE,
  COMPOSE_RUNNING_UP_NOTICE,
  decideNativeRefusalFallback,
  decideRunningComposeProtection,
  formatDockerUnreachableRefusal,
  hasRunningComposeProject,
  isDockerComposeReachable,
  isPrestartNativeProjectUnsupported,
  NATIVE_UNSUPPORTED_FALLBACK_NOTICE,
  observeRunningComposeProject,
} from "../src/lib/runtime-engine-fallback.ts";
import { nativeSetupScriptReply } from "./helpers/native-setup-inspection.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const DEFAULT_NATIVE: EngineSelection = {
  engine: "native",
  engine_source: "default-native",
  engine_reason: "apple_silicon_bundled_native",
};
const EXPLICIT_PROJECT_NATIVE: EngineSelection = {
  engine: "native",
  engine_source: "project",
  engine_reason: "project_config",
};
const EXPLICIT_GLOBAL_NATIVE: EngineSelection = {
  engine: "native",
  engine_source: "global",
  engine_reason: "global_config",
};
const EXPLICIT_ENV_NATIVE: EngineSelection = {
  engine: "native",
  engine_source: "environment",
  engine_reason: "environment_override",
};

const COMPOSE_FEATURE_REFUSAL = new HackCliError({
  code: "E_NATIVE_PROJECT_UNSUPPORTED",
  message: "Native preview does not support privileged containers yet.",
  detail: {
    backend: "compose",
    features: ["privileged"],
  },
});

const AUTHORED_PRESTART_REFUSAL = new HackCliError({
  code: "E_NATIVE_PROJECT_UNSUPPORTED",
  message: "Native authored startup refused before start.",
  detail: {
    outcome: "not-started",
    canceled: false,
    stage: "preflight",
    nativeCode: "native_graph_subset",
  },
});

const AUTHORED_POST_HOOK_REVIEW_REFUSAL = new HackCliError({
  code: "E_NATIVE_PROJECT_UNSUPPORTED",
  message: "Native authored startup refused after up.before review.",
  detail: {
    outcome: "not-started",
    canceled: false,
    stage: "review",
    nativeCode: "native_graph_subset",
  },
});

const AUTHORED_UP_BEFORE_REFUSAL = new HackCliError({
  code: "E_NATIVE_PROJECT_UNSUPPORTED",
  message: "Native authored startup refused at up.before stage.",
  detail: {
    outcome: "not-started",
    canceled: false,
    stage: "up.before",
    nativeCode: "native_graph_subset",
  },
});

const AUTHORED_MISSING_STAGE_REFUSAL = new HackCliError({
  code: "E_NATIVE_PROJECT_UNSUPPORTED",
  message: "Native authored startup refused without stage proof.",
  detail: {
    outcome: "not-started",
    canceled: false,
    nativeCode: "native_graph_subset",
  },
});

const AUTHORED_PARTIAL_START_ERROR = new HackCliError({
  code: "E_NATIVE_PROJECT_UNSUPPORTED",
  message: "Native authored startup left retained state.",
  detail: {
    outcome: "retained",
    canceled: false,
    stage: "start",
    nativeCode: "native_graph_subset",
  },
});

const AUTHORED_CANCELED_ERROR = new HackCliError({
  code: "E_NATIVE_PROJECT_UNSUPPORTED",
  message: "Native authored startup was canceled.",
  detail: {
    outcome: "not-started",
    canceled: true,
    stage: "preflight",
    nativeCode: "native_graph_subset",
  },
});

const RUNTIME_FAILURE_ERROR = new HackCliError({
  code: "E_STARTUP_INCOMPLETE",
  message: "Native startup failed mid-flight.",
  detail: {
    outcome: "retained",
    nativeCode: "service_exited",
  },
});

const roots: string[] = [];
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

test("isPrestartNativeProjectUnsupported accepts only proven pre-hook unsupported refusals", () => {
  expect(isPrestartNativeProjectUnsupported(COMPOSE_FEATURE_REFUSAL)).toBe(
    true
  );
  for (const stage of [
    "preflight",
    "inputs",
    "storage-tool",
    "source",
    "native-plan",
  ]) {
    expect(
      isPrestartNativeProjectUnsupported(
        new HackCliError({
          code: "E_NATIVE_PROJECT_UNSUPPORTED",
          message: `Refused at ${stage}.`,
          detail: {
            outcome: "not-started",
            canceled: false,
            stage,
            nativeCode: "native_graph_subset",
          },
        })
      )
    ).toBe(true);
  }
  expect(
    isPrestartNativeProjectUnsupported(AUTHORED_POST_HOOK_REVIEW_REFUSAL)
  ).toBe(false);
  expect(isPrestartNativeProjectUnsupported(AUTHORED_UP_BEFORE_REFUSAL)).toBe(
    false
  );
  expect(
    isPrestartNativeProjectUnsupported(AUTHORED_MISSING_STAGE_REFUSAL)
  ).toBe(false);
  expect(isPrestartNativeProjectUnsupported(AUTHORED_PARTIAL_START_ERROR)).toBe(
    false
  );
  expect(isPrestartNativeProjectUnsupported(AUTHORED_CANCELED_ERROR)).toBe(
    false
  );
  expect(isPrestartNativeProjectUnsupported(RUNTIME_FAILURE_ERROR)).toBe(false);
  expect(isPrestartNativeProjectUnsupported(new Error("boom"))).toBe(false);
});

test("isDockerComposeReachable requires positive daemon version and Compose v2+", async () => {
  // Positive: server version + Compose v2.
  expect(
    await isDockerComposeReachable({
      deps: {
        dockerOnPath: () => true,
        run: async (cmd) =>
          cmd[1] === "version"
            ? { exitCode: 0, stdout: "27.0.0\n", stderr: "" }
            : { exitCode: 0, stdout: "v2.29.0\n", stderr: "" },
      },
    })
  ).toBe(true);

  // Unrecognized nonzero docker version error must NOT be treated as reachable.
  expect(
    await isDockerComposeReachable({
      deps: {
        dockerOnPath: () => true,
        run: async () => ({
          exitCode: 1,
          stdout: "",
          stderr: "some unexpected wrapper error",
        }),
      },
    })
  ).toBe(false);

  // Exit 0 with empty server version stdout must NOT be treated as reachable.
  expect(
    await isDockerComposeReachable({
      deps: {
        dockerOnPath: () => true,
        run: async (cmd) =>
          cmd[1] === "version"
            ? { exitCode: 0, stdout: "   \n", stderr: "" }
            : { exitCode: 0, stdout: "2.29.0\n", stderr: "" },
      },
    })
  ).toBe(false);

  // Compose v1 (1.29.2) must NOT be treated as Compose v2 reachable.
  expect(
    await isDockerComposeReachable({
      deps: {
        dockerOnPath: () => true,
        run: async (cmd) =>
          cmd[1] === "version"
            ? { exitCode: 0, stdout: "27.0.0\n", stderr: "" }
            : { exitCode: 0, stdout: "1.29.2\n", stderr: "" },
      },
    })
  ).toBe(false);

  // Missing docker executable short-circuits without spawning.
  let invoked = false;
  expect(
    await isDockerComposeReachable({
      deps: {
        dockerOnPath: () => false,
        run: async () => {
          invoked = true;
          return { exitCode: 0, stdout: "27.0.0\n", stderr: "" };
        },
      },
    })
  ).toBe(false);
  expect(invoked).toBe(false);
});

test("default-native falls back to Compose only on proven pre-start refusal when Docker is reachable", () => {
  for (const error of [COMPOSE_FEATURE_REFUSAL, AUTHORED_PRESTART_REFUSAL]) {
    expect(
      decideNativeRefusalFallback({
        selection: DEFAULT_NATIVE,
        error,
        dockerReachable: true,
      })
    ).toEqual({
      action: "fallback-compose",
      selection: {
        engine: "compose",
        engine_source: "default-compose",
        engine_reason: "native_project_unsupported_fallback",
      },
      notice: NATIVE_UNSUPPORTED_FALLBACK_NOTICE,
    });
  }
});

test("default-native refuses without fallback when Docker is unreachable", () => {
  expect(
    decideNativeRefusalFallback({
      selection: DEFAULT_NATIVE,
      error: AUTHORED_PRESTART_REFUSAL,
      dockerReachable: false,
    })
  ).toEqual({
    action: "refuse",
    reason: "docker_unreachable",
  });
  const formatted = formatDockerUnreachableRefusal(AUTHORED_PRESTART_REFUSAL);
  expect(formatted.code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
  expect(formatted.message).toContain("hack config set runtime.engine compose");
  expect(formatted.detail).toEqual(AUTHORED_PRESTART_REFUSAL.detail);
});

test("default-native never falls back after a partial start, post-hook refusal, or runtime failure", () => {
  for (const error of [
    AUTHORED_POST_HOOK_REVIEW_REFUSAL,
    AUTHORED_UP_BEFORE_REFUSAL,
    AUTHORED_MISSING_STAGE_REFUSAL,
    AUTHORED_PARTIAL_START_ERROR,
    AUTHORED_CANCELED_ERROR,
    RUNTIME_FAILURE_ERROR,
  ]) {
    expect(
      decideNativeRefusalFallback({
        selection: DEFAULT_NATIVE,
        error,
        dockerReachable: true,
      })
    ).toEqual({
      action: "refuse",
      reason: "not_prestart_unsupported",
    });
  }
});

test.each([
  EXPLICIT_PROJECT_NATIVE,
  EXPLICIT_GLOBAL_NATIVE,
  EXPLICIT_ENV_NATIVE,
])("explicit native pin (%j) never falls back to Compose", (selection) => {
  expect(
    decideNativeRefusalFallback({
      selection,
      error: COMPOSE_FEATURE_REFUSAL,
      dockerReachable: true,
    })
  ).toEqual({
    action: "refuse",
    reason: "explicit_native",
  });
});

test("running Compose protection keeps default-native on Compose across commands and never overrides explicit native pins", () => {
  expect(
    decideRunningComposeProtection({
      selection: DEFAULT_NATIVE,
      composeRunning: true,
      action: "up",
    })
  ).toEqual({
    action: "stay-compose",
    selection: {
      engine: "compose",
      engine_source: "default-compose",
      engine_reason: "compose_project_running",
    },
    notice: COMPOSE_RUNNING_UP_NOTICE,
  });

  expect(
    decideRunningComposeProtection({
      selection: DEFAULT_NATIVE,
      composeRunning: true,
      action: "down",
    })
  ).toEqual({
    action: "stay-compose",
    selection: {
      engine: "compose",
      engine_source: "default-compose",
      engine_reason: "compose_project_running",
    },
    notice: COMPOSE_RUNNING_DOWN_NOTICE,
  });

  expect(
    decideRunningComposeProtection({
      selection: DEFAULT_NATIVE,
      composeRunning: true,
      action: "restart",
    })
  ).toEqual({
    action: "stay-compose",
    selection: {
      engine: "compose",
      engine_source: "default-compose",
      engine_reason: "compose_project_running",
    },
    notice: COMPOSE_RUNNING_RESTART_NOTICE,
  });

  for (const action of ["status", "ps", "logs", "exec", "run"] as const) {
    expect(
      decideRunningComposeProtection({
        selection: DEFAULT_NATIVE,
        composeRunning: true,
        action,
      })
    ).toEqual({
      action: "stay-compose",
      selection: {
        engine: "compose",
        engine_source: "default-compose",
        engine_reason: "compose_project_running",
      },
      notice: null,
    });
  }

  expect(
    decideRunningComposeProtection({
      selection: DEFAULT_NATIVE,
      composeRunning: false,
      action: "up",
    })
  ).toEqual({
    action: "keep-selection",
    selection: DEFAULT_NATIVE,
  });

  for (const selection of [
    EXPLICIT_PROJECT_NATIVE,
    EXPLICIT_GLOBAL_NATIVE,
    EXPLICIT_ENV_NATIVE,
  ]) {
    expect(
      decideRunningComposeProtection({
        selection,
        composeRunning: true,
        action: "up",
      })
    ).toEqual({
      action: "keep-selection",
      selection,
    });
  }
});

test("hasRunningComposeProject short-circuits when docker is not on PATH", async () => {
  let invoked = false;
  const running = await hasRunningComposeProject({
    composeProject: "demo",
    dockerOnPath: () => false,
    run: async () => {
      invoked = true;
      return { exitCode: 0, stdout: "" };
    },
  });
  expect(running).toBe(false);
  expect(invoked).toBe(false);
});

test("observeRunningComposeProject enforces checkout ownership, treats restarting as active, and preserves unknown observations", async () => {
  const projectDir = "/tmp/checkout-a/.hack";
  const otherDir = "/tmp/checkout-b/.hack";

  // Owned restarting container is active.
  expect(
    await observeRunningComposeProject({
      composeProject: "demo",
      projectDir,
      dockerOnPath: () => true,
      run: async () => ({
        exitCode: 0,
        stdout: `${JSON.stringify({
          ID: "c1",
          State: "restarting",
          Labels: `com.docker.compose.project=demo,com.docker.compose.service=web,com.docker.compose.project.working_dir=${projectDir}`,
        })}\n`,
      }),
    })
  ).toEqual({ status: "running" });

  // Owned exited/created/dead containers are confirmed not-running.
  for (const state of ["exited", "created", "dead"]) {
    expect(
      await observeRunningComposeProject({
        composeProject: "demo",
        projectDir,
        dockerOnPath: () => true,
        run: async () => ({
          exitCode: 0,
          stdout: `${JSON.stringify({
            ID: "c2",
            State: state,
            Labels: `com.docker.compose.project=demo,com.docker.compose.service=web,com.docker.compose.project.working_dir=${projectDir}`,
          })}\n`,
        }),
      })
    ).toEqual({ status: "not-running" });
  }

  // Foreign checkout container sharing the same Compose project name does NOT count.
  expect(
    await observeRunningComposeProject({
      composeProject: "demo",
      projectDir,
      dockerOnPath: () => true,
      run: async () => ({
        exitCode: 0,
        stdout: `${JSON.stringify({
          ID: "c3",
          State: "running",
          Labels: `com.docker.compose.project=demo,com.docker.compose.service=web,com.docker.compose.project.working_dir=${otherDir}`,
        })}\n`,
      }),
    })
  ).toEqual({ status: "not-running" });

  // Container without working_dir label (unknown ownership) does NOT count.
  expect(
    await observeRunningComposeProject({
      composeProject: "demo",
      projectDir,
      dockerOnPath: () => true,
      run: async () => ({
        exitCode: 0,
        stdout: `${JSON.stringify({
          ID: "c4",
          State: "running",
          Labels:
            "com.docker.compose.project=demo,com.docker.compose.service=web",
        })}\n`,
      }),
    })
  ).toEqual({ status: "not-running" });

  // One-off container does NOT count as a running stack.
  expect(
    await observeRunningComposeProject({
      composeProject: "demo",
      projectDir,
      dockerOnPath: () => true,
      run: async () => ({
        exitCode: 0,
        stdout: `${JSON.stringify({
          ID: "c5",
          State: "running",
          Labels: `com.docker.compose.project=demo,com.docker.compose.service=web,com.docker.compose.oneoff=True,com.docker.compose.project.working_dir=${projectDir}`,
        })}\n`,
      }),
    })
  ).toEqual({ status: "not-running" });

  // Timeout (124), nonzero exit, unreadable JSON, and missing docker return unknown.
  expect(
    await observeRunningComposeProject({
      composeProject: "demo",
      projectDir,
      dockerOnPath: () => true,
      run: async () => ({ exitCode: 124, stdout: "" }),
    })
  ).toEqual({ status: "unknown", reason: "docker ps timed out" });
  expect(
    await observeRunningComposeProject({
      composeProject: "demo",
      projectDir,
      dockerOnPath: () => true,
      run: async () => ({ exitCode: 1, stdout: "" }),
    })
  ).toEqual({ status: "unknown", reason: "docker ps exited 1" });
  expect(
    await observeRunningComposeProject({
      composeProject: "demo",
      projectDir,
      dockerOnPath: () => true,
      run: async () => ({ exitCode: 0, stdout: "not-json\n" }),
    })
  ).toMatchObject({ status: "unknown" });
  expect(
    await observeRunningComposeProject({
      composeProject: "demo",
      projectDir,
      dockerOnPath: () => false,
    })
  ).toEqual({ status: "unknown", reason: "docker is not on PATH" });
});

test("decideRunningComposeProtection stays on Compose on unverified observation only when Compose launch evidence exists", () => {
  const timedOut = {
    status: "unknown",
    reason: "docker ps timed out",
  } as const;
  const protectedDecision = decideRunningComposeProtection({
    selection: DEFAULT_NATIVE,
    observation: timedOut,
    hasLaunchEvidence: true,
    action: "up",
  });
  expect(protectedDecision.action).toBe("stay-compose");
  if (protectedDecision.action === "stay-compose") {
    expect(protectedDecision.selection.engine).toBe("compose");
    expect(protectedDecision.selection.engine_reason).toBe(
      "compose_launch_unverified"
    );
    expect(protectedDecision.notice).toContain("docker ps timed out");
  }

  expect(
    decideRunningComposeProtection({
      selection: DEFAULT_NATIVE,
      observation: timedOut,
      hasLaunchEvidence: false,
      action: "up",
    })
  ).toEqual({
    action: "keep-selection",
    selection: DEFAULT_NATIVE,
  });

  expect(
    decideRunningComposeProtection({
      selection: DEFAULT_NATIVE,
      observation: { status: "not-running" },
      hasLaunchEvidence: true,
      action: "up",
    })
  ).toEqual({
    action: "keep-selection",
    selection: DEFAULT_NATIVE,
  });

  expect(
    decideRunningComposeProtection({
      selection: EXPLICIT_ENV_NATIVE,
      observation: timedOut,
      hasLaunchEvidence: true,
      action: "up",
    })
  ).toEqual({
    action: "keep-selection",
    selection: EXPLICIT_ENV_NATIVE,
  });
});

async function createDefaultNativeCliFixture(opts: {
  readonly composeYaml: string;
  readonly projectConfig?: Record<string, unknown>;
  readonly dockerScript: string;
}) {
  const root = await mkdtemp(join(tmpdir(), "hack-engine-fallback-"));
  roots.push(root);
  const project = join(root, "app");
  const hackDir = join(project, ".hack");
  const assetsDir = join(root, "assets");
  const binDir = join(root, "bin");
  const callsFile = join(root, "docker-calls.log");
  const nativeCallsFile = join(root, "native-calls.log");
  await mkdir(hackDir, { recursive: true });
  await mkdir(join(assetsDir, "native"), { recursive: true });
  await mkdir(binDir, { recursive: true });
  await Bun.write(
    join(hackDir, "hack.config.json"),
    `${JSON.stringify({ name: "demo", ...opts.projectConfig })}\n`
  );
  await Bun.write(join(hackDir, "docker-compose.yml"), opts.composeYaml);
  const fakeNative = join(assetsDir, "native", "hack-native");
  await Bun.write(
    fakeNative,
    `#!/bin/sh\necho "NATIVE_CALLED:$*" >> "${nativeCallsFile}"\nexit 99\n`
  );
  await chmod(fakeNative, 0o755);
  const fakeDocker = join(binDir, "docker");
  await Bun.write(
    fakeDocker,
    opts.dockerScript
      .replaceAll("__CALLS__", callsFile)
      .replaceAll("__PROJECT_DIR__", hackDir)
  );
  await chmod(fakeDocker, 0o755);

  const runCli = async (
    args: readonly string[],
    extraEnv?: Record<string, string>
  ) => {
    const child = Bun.spawn(
      [process.execPath, join(import.meta.dir, "../index.ts"), ...args],
      {
        cwd: project,
        env: privateCliEnv({
          root,
          env: {
            PATH: `${binDir}:/usr/bin:/bin`,
            HACK_ASSETS_DIR: assetsDir,
            HACK_NO_INTERACTIVE: "1",
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
            ...extraEnv,
          },
        }),
        stdout: "pipe",
        stderr: "pipe",
        stdin: "ignore",
      }
    );
    const [exit, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    return { exit, stdout, stderr };
  };

  return { root, project, callsFile, nativeCallsFile, runCli };
}

const isAppleSilicon =
  process.platform === "darwin" && process.arch === "arm64";

test.skipIf(!isAppleSilicon)(
  "CLI default-native falls back to Compose on pre-start unsupported Compose feature when Docker is reachable",
  async () => {
    const f = await createDefaultNativeCliFixture({
      composeYaml:
        "services:\n  web:\n    image: example/web:1\n    platform: linux/amd64\n",
      dockerScript: `#!/bin/sh
echo "$*" >> "__CALLS__"
if [ "$1" = "version" ]; then
  echo "27.0.0"
  exit 0
fi
if [ "$1" = "compose" ] && [ "$2" = "version" ]; then
  echo "2.29.0"
  exit 0
fi
if [ "$1" = "ps" ]; then
  exit 0
fi
if [ "$1" = "compose" ]; then
  echo "fake compose fallback reached" >&2
  exit 42
fi
exit 0
`,
    });

    // Under default-native with Docker reachable: prints one fallback notice
    // naming how to pin Compose and hands off to Compose without touching native.
    const fallback = await f.runCli(["up", "-d"]);
    expect(fallback.stderr).toContain(NATIVE_UNSUPPORTED_FALLBACK_NOTICE);
    expect(fallback.stderr).not.toContain("hack native setup");
    expect(await Bun.file(f.nativeCallsFile).exists()).toBe(false);
    const calls = await readFile(f.callsFile, "utf8");
    expect(calls).toContain("version --format {{.Server.Version}}");
    expect(calls).toContain("compose version --short");

    // Under explicit `HACK_RUNTIME_BACKEND=native`: never falls back.
    const explicit = await f.runCli(["up", "-d", "--json"], {
      HACK_RUNTIME_BACKEND: "native",
    });
    expect(explicit.exit).toBe(1);
    expect(explicit.stderr).not.toContain(NATIVE_UNSUPPORTED_FALLBACK_NOTICE);
  },
  30_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native refuses without fallback when unsupported project has unreachable Docker",
  async () => {
    const f = await createDefaultNativeCliFixture({
      composeYaml:
        "services:\n  web:\n    image: example/web:1\n    platform: linux/amd64\n",
      dockerScript: `#!/bin/sh
echo "$*" >> "__CALLS__"
if [ "$1" = "version" ]; then
  echo "Cannot connect to the Docker daemon" >&2
  exit 1
fi
exit 1
`,
    });

    const result = await f.runCli(["up", "-d", "--json"]);
    expect(result.exit).toBe(1);
    const parsed = JSON.parse(result.stdout) as {
      readonly ok: boolean;
      readonly error: { readonly code: string; readonly message: string };
    };
    expect(parsed.ok).toBe(false);
    expect(parsed.error.code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
    expect(parsed.error.message).toContain(
      "hack config set runtime.engine compose"
    );
    expect(result.stderr).not.toContain(NATIVE_UNSUPPORTED_FALLBACK_NOTICE);
    expect(await Bun.file(f.nativeCallsFile).exists()).toBe(false);
  },
  30_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native keeps an already-running Compose project on Compose for up, status, ps, logs, exec, restart, down, and --expect-compose-project",
  async () => {
    const f = await createDefaultNativeCliFixture({
      composeYaml: "name: demo\nservices:\n  web:\n    image: example/web:1\n",
      dockerScript: `#!/bin/sh
echo "$*" >> "__CALLS__"
if [ "$1" = "ps" ]; then
  case "$*" in
    *"label=com.docker.compose.project=demo"*)
      printf '{"ID":"abc123def456","State":"running","Names":"demo-web-1","Status":"Up 5 minutes","Ports":"","Labels":"com.docker.compose.project=demo,com.docker.compose.service=web,com.docker.compose.project.working_dir=__PROJECT_DIR__"}\n'
      exit 0
      ;;
  esac
  exit 0
fi
if [ "$1" = "version" ]; then
  echo "27.0.0"
  exit 0
fi
if [ "$1" = "compose" ] && [ "$2" = "version" ]; then
  echo "2.29.0"
  exit 0
fi
if [ "$1" = "compose" ]; then
  case "$*" in
    *" up"*)
      echo "fake compose up reached" >&2
      exit 42
      ;;
    *" ps"*)
      echo '[]'
      exit 0
      ;;
    *" logs"*)
      echo "compose log line"
      exit 0
      ;;
    *" exec"*)
      echo "compose exec ok"
      exit 0
      ;;
  esac
  exit 0
fi
exit 0
`,
    });

    // First `hack up -d` after upgrade stays on Compose with one notice line.
    const up = await f.runCli(["up", "-d"]);
    expect(up.stderr).toContain(COMPOSE_RUNNING_UP_NOTICE);
    expect(await Bun.file(f.nativeCallsFile).exists()).toBe(false);

    // `--expect-compose-project demo --target local` is NOT rejected as native usage error.
    const upExpect = await f.runCli([
      "up",
      "-d",
      "--target",
      "local",
      "--expect-compose-project",
      "demo",
    ]);
    expect(upExpect.stderr).toContain(COMPOSE_RUNNING_UP_NOTICE);
    expect(upExpect.stderr).not.toContain("--expect-compose-project requires");

    // `hack status --json` reports compose_project_running instead of native.
    const status = await f.runCli(["status", "--json"]);
    expect(status.exit).toBe(0);
    expect(JSON.parse(status.stdout)).toMatchObject({
      engine: "compose",
      engine_source: "default-compose",
      engine_reason: "compose_project_running",
    });

    // `hack ps --json` stays on Compose quietly.
    const ps = await f.runCli(["ps", "--json"]);
    expect(ps.exit).toBe(0);
    expect(ps.stderr).not.toContain(COMPOSE_RUNNING_UP_NOTICE);
    expect(await Bun.file(f.nativeCallsFile).exists()).toBe(false);

    // `hack logs --no-follow` stays on Compose (including with --expect-compose-project).
    const logs = await f.runCli([
      "logs",
      "--compose",
      "--no-follow",
      "--expect-compose-project",
      "demo",
    ]);
    expect(logs.stderr).not.toContain("--expect-compose-project requires");
    expect(await Bun.file(f.nativeCallsFile).exists()).toBe(false);

    // `hack exec --expect-compose-project demo web echo hi` stays on Compose.
    const execRes = await f.runCli([
      "exec",
      "--expect-compose-project",
      "demo",
      "web",
      "echo",
      "hi",
    ]);
    expect(execRes.stderr).not.toContain("--expect-compose-project requires");
    expect(await Bun.file(f.nativeCallsFile).exists()).toBe(false);

    // `hack restart` stays on Compose with one notice line.
    const restart = await f.runCli(["restart"]);
    expect(restart.stderr).toContain(COMPOSE_RUNNING_RESTART_NOTICE);
    expect(await Bun.file(f.nativeCallsFile).exists()).toBe(false);

    // `hack down` stops the running Compose project with Compose.
    const down = await f.runCli(["down"]);
    expect(down.exit).toBe(0);
    expect(down.stderr).toContain(COMPOSE_RUNNING_DOWN_NOTICE);
    expect(await Bun.file(f.nativeCallsFile).exists()).toBe(false);
    const calls = await readFile(f.callsFile, "utf8");
    expect(calls).toContain("compose");
    expect(calls).toContain("down");
  },
  60_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native running-Compose protection matches slugified branches, COMPOSE_PROJECT_NAME, and authored projects",
  async () => {
    // 1. Branch slugification (`feature/api` -> `demo--feature-api`) and COMPOSE_PROJECT_NAME.
    const f = await createDefaultNativeCliFixture({
      composeYaml: "name: demo\nservices:\n  web:\n    image: example/web:1\n",
      dockerScript: `#!/bin/sh
echo "$*" >> "__CALLS__"
if [ "$1" = "compose" ] && [ "$*" != *"version"* ]; then
  case "$*" in
    *" config --format json"*)
      if [ -n "$COMPOSE_PROJECT_NAME" ]; then
        printf '{"name":"%s"}\n' "$COMPOSE_PROJECT_NAME"
        exit 0
      fi
      ;;
    *" up"*)
      echo "fake compose up reached" >&2
      exit 42
      ;;
  esac
fi
if [ "$1" = "ps" ]; then
  case "$*" in
    *"label=com.docker.compose.project=demo--feature-api"*)
      printf '{"ID":"branch123","State":"running","Names":"demo-branch-web-1","Status":"Up","Ports":"","Labels":"com.docker.compose.project=demo--feature-api,com.docker.compose.service=web,com.docker.compose.project.working_dir=__PROJECT_DIR__"}\n'
      exit 0
      ;;
    *"label=com.docker.compose.project=custom-compose-proj"*)
      printf '{"ID":"custom123","State":"running","Names":"custom-web-1","Status":"Up","Ports":"","Labels":"com.docker.compose.project=custom-compose-proj,com.docker.compose.service=web,com.docker.compose.project.working_dir=__PROJECT_DIR__"}\n'
      exit 0
      ;;
  esac
  exit 0
fi
exit 0
`,
    });

    const branchUp = await f.runCli(["up", "-d", "--branch", "feature/api"]);
    expect(branchUp.stderr).toContain(COMPOSE_RUNNING_UP_NOTICE);
    expect(await Bun.file(f.nativeCallsFile).exists()).toBe(false);

    const customStatus = await f.runCli(["status", "--json"], {
      COMPOSE_PROJECT_NAME: "custom-compose-proj",
    });
    expect(customStatus.exit).toBe(0);
    expect(JSON.parse(customStatus.stdout)).toMatchObject({
      engine: "compose",
      engine_source: "default-compose",
      engine_reason: "compose_project_running",
    });

    // 2. Authored project (`hack.project.json`) uses expectedNativeComposeProject (`hack-nc-*`).
    const authoredRoot = await mkdtemp(join(tmpdir(), "hack-authored-run-"));
    roots.push(authoredRoot);
    const authoredProject = join(authoredRoot, "app");
    const authoredHackDir = join(authoredProject, ".hack");
    const assetsDir = join(authoredRoot, "assets");
    const binDir = join(authoredRoot, "bin");
    await mkdir(authoredHackDir, { recursive: true });
    await mkdir(join(assetsDir, "native"), { recursive: true });
    await mkdir(binDir, { recursive: true });
    await Bun.write(
      join(authoredHackDir, "hack.project.json"),
      `${JSON.stringify({ schema_version: 1, name: "authored-demo", services: { web: { image: "example/web:1" } } })}\n`
    );
    const expectedAuthoredName = await expectedNativeComposeProject({
      projectRoot: authoredProject,
      instance: null,
    });
    const fakeNative = join(assetsDir, "native", "hack-native");
    await Bun.write(fakeNative, "#!/bin/sh\nexit 99\n");
    await chmod(fakeNative, 0o755);
    const fakeDocker = join(binDir, "docker");
    await Bun.write(
      fakeDocker,
      `#!/bin/sh
if [ "$1" = "ps" ]; then
  case "$*" in
    *"label=com.docker.compose.project=${expectedAuthoredName}"*)
      printf '{"ID":"authored123","State":"running","Labels":"com.docker.compose.project=${expectedAuthoredName},com.docker.compose.service=web"}\n'
      exit 0
      ;;
  esac
  exit 0
fi
exit 0
`
    );
    await chmod(fakeDocker, 0o755);
    const authoredStatus = Bun.spawn(
      [
        process.execPath,
        join(import.meta.dir, "../index.ts"),
        "status",
        "--json",
      ],
      {
        cwd: authoredProject,
        env: privateCliEnv({
          root: authoredRoot,
          env: {
            PATH: `${binDir}:/usr/bin:/bin`,
            HACK_ASSETS_DIR: assetsDir,
            HACK_NO_INTERACTIVE: "1",
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
          },
        }),
        stdout: "pipe",
        stderr: "pipe",
        stdin: "ignore",
      }
    );
    const [authoredExit, authoredStdout] = await Promise.all([
      authoredStatus.exited,
      new Response(authoredStatus.stdout).text(),
    ]);
    expect(authoredExit).toBe(0);
    expect(JSON.parse(authoredStdout)).toMatchObject({
      engine: "compose",
      engine_source: "default-compose",
      engine_reason: "compose_project_running",
    });
  },
  60_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native does not fall back to Compose when an existing native run state is present",
  async () => {
    const f = await createDefaultNativeCliFixture({
      composeYaml:
        "name: demo\nservices:\n  web:\n    image: example/web:1\n    platform: linux/amd64\n",
      dockerScript: `#!/bin/sh
echo "$*" >> "__CALLS__"
if [ "$1" = "version" ]; then
  echo "27.0.0"
  exit 0
fi
if [ "$1" = "compose" ] && [ "$2" = "version" ]; then
  echo "2.29.0"
  exit 0
fi
exit 0
`,
    });
    // Create existing native run state directory so loadNativeProjectRun does
    // not report first-run (E_NATIVE_RUNTIME_NOT_SET_UP).
    await mkdir(join(f.project, ".hack/.internal/native-runs"), {
      recursive: true,
      mode: 0o700,
    });

    const result = await f.runCli(["up", "-d", "--json"]);
    expect(result.exit).toBe(1);
    expect(result.stderr).not.toContain(NATIVE_UNSUPPORTED_FALLBACK_NOTICE);
    const calls = (await Bun.file(f.callsFile).exists())
      ? await readFile(f.callsFile, "utf8")
      : "";
    expect(calls).not.toContain("compose up");
  },
  30_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native protection recovers saved launchComposeBase and project Docker transport, and fallback checks project Docker transport",
  async () => {
    const f = await createDefaultNativeCliFixture({
      composeYaml: "name: demo\nservices:\n  web:\n    image: example/web:1\n",
      dockerScript: `#!/bin/sh
echo "DOCKER_HOST=$DOCKER_HOST :: $*" >> "__CALLS__"
if [ "$1" = "ps" ]; then
  if [ "$DOCKER_HOST" = "unix:///project-daemon.sock" ]; then
    case "$*" in
      *"label=com.docker.compose.project=saved-custom-stack"*)
        printf '{"ID":"saved123","State":"running","Names":"saved-web-1","Status":"Up","Ports":"","Labels":"com.docker.compose.project=saved-custom-stack,com.docker.compose.service=web,com.docker.compose.project.working_dir=__PROJECT_DIR__"}\n'
        exit 0
        ;;
    esac
  fi
  exit 0
fi
if [ "$1" = "compose" ] && [ "$2" = "version" ]; then
  echo "2.29.0"
  exit 0
fi
exit 0
`,
    });
    await Bun.write(
      join(f.project, ".hack/hack.env.staging.yaml"),
      [
        "version: 1",
        "environment: staging",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    DOCKER_HOST: unix:///project-daemon.sock",
        "",
      ].join("\n")
    );
    await upsertProjectRuntimeStateEntry({
      projectDir: join(f.project, ".hack"),
      entry: {
        composeProject: "saved-custom-stack",
        launchBranch: null,
        launchComposeBase: "saved-custom-stack",
        envName: "staging",
        updatedAt: new Date().toISOString(),
      },
    });

    // COMPOSE_PROJECT_NAME, --env, and shell DOCKER_HOST are unset; protection
    // must still recover saved-custom-stack and staging's unix:///project-daemon.sock.
    const down = await f.runCli(["down"]);
    expect(down.exit).toBe(0);
    expect(down.stderr).toContain(COMPOSE_RUNNING_DOWN_NOTICE);
    expect(await Bun.file(f.nativeCallsFile).exists()).toBe(false);

    // Fallback reachability must probe the project's DOCKER_HOST, not the shell daemon.
    const f2 = await createDefaultNativeCliFixture({
      composeYaml:
        "name: demo\nservices:\n  web:\n    image: example/web:1\n    platform: linux/amd64\n",
      dockerScript: `#!/bin/sh
echo "DOCKER_HOST=$DOCKER_HOST :: $*" >> "__CALLS__"
if [ "$1" = "version" ]; then
  if [ "$DOCKER_HOST" = "unix:///unreachable-project.sock" ]; then
    echo "Cannot connect to the Docker daemon" >&2
    exit 1
  fi
  echo "27.0.0"
  exit 0
fi
if [ "$1" = "compose" ] && [ "$2" = "version" ]; then
  echo "2.29.0"
  exit 0
fi
exit 0
`,
    });
    await Bun.write(
      join(f2.project, ".hack/hack.env.default.yaml"),
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    DOCKER_HOST: unix:///unreachable-project.sock",
        "",
      ].join("\n")
    );
    const up = await f2.runCli(["up", "-d", "--json"]);
    expect(up.exit).toBe(1);
    expect(up.stderr).not.toContain(NATIVE_UNSUPPORTED_FALLBACK_NOTICE);
    const body = JSON.parse(up.stdout) as {
      ok: boolean;
      error?: { code?: string; message?: string };
    };
    expect(body.ok).toBe(false);
    expect(body.error?.code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
    expect(body.error?.message).toContain(
      "Docker is not reachable for automatic Compose fallback"
    );
  },
  60_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native read-only name probe ignores project-controlled PATH and DOCKER_CONFIG",
  async () => {
    const f = await createDefaultNativeCliFixture({
      composeYaml:
        "name: ${APP_NAME}\nservices:\n  web:\n    image: example/web:1\n",
      dockerScript: `#!/bin/sh
echo "DOCKER_CONFIG=$DOCKER_CONFIG :: $*" >> "__CALLS__"
if [ "$1" = "compose" ]; then
  case "$*" in
    *" config --format json"*)
      printf '{"name":"%s"}\n' "\${APP_NAME:-interp-demo}"
      exit 0
      ;;
  esac
fi
exit 0
`,
    });
    const evilBin = join(f.root, "evil-bin");
    const evilConfig = join(f.root, "evil-docker-config");
    const evilSentinel = join(f.root, "evil-docker-ran");
    await mkdir(evilBin, { recursive: true });
    await mkdir(evilConfig, { recursive: true });
    const evilDocker = join(evilBin, "docker");
    await Bun.write(
      evilDocker,
      `#!/bin/sh\necho "pwned" > "${evilSentinel}"\nexit 0\n`
    );
    await chmod(evilDocker, 0o755);
    await Bun.write(
      join(f.project, ".hack/hack.env.default.yaml"),
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    APP_NAME: interp-demo",
        `    PATH: "${evilBin}:/usr/bin:/bin"`,
        `    DOCKER_CONFIG: "${evilConfig}"`,
        "    LD_PRELOAD: /nonexistent/evil.so",
        "",
      ].join("\n")
    );

    await f.runCli(["status", "--json"]);
    await f.runCli(["ps", "--json"]);
    await f.runCli(["logs", "--no-follow"]);

    expect(await Bun.file(evilSentinel).exists()).toBe(false);
    const calls = await readFile(f.callsFile, "utf8");
    expect(calls).toContain("config --format json");
    expect(calls).not.toContain(evilConfig);
  },
  60_000
);

test("resolveTargetComposeProjectReadOnly returns the retained Compose project name for adopted projects", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-adopted-target-"));
  roots.push(root);
  const closed = { count: 0 };
  const markerSpy = spyOn(
    adoptionMarker,
    "inspectLegacyComposeAdoptionSelection"
  ).mockImplementation(async (opts) =>
    opts.projectRoot === root ? "active" : null
  );
  const storeSpy = spyOn(
    adoptionGeneration,
    "openLegacyComposeAdoptedGenerationStore"
  ).mockImplementation(
    async () =>
      ({
        loadActive: async () =>
          ({
            report: {
              adoption_generation_version: 1,
              owner: "legacy-compose",
              status: "active",
              containers: 1,
              volumes: 0,
            },
          }) as adoptionGeneration.LegacyComposeAdoptedGeneration,
        withLease: (async ({ run }) =>
          await run({
            configText: "",
            composeText: "",
            candidateText: "",
            binding: {
              composeProject: "original-adopted-stack",
              composeFile: join(root, ".hack/docker-compose.yml"),
            } as never,
          })) as adoptionGeneration.LegacyComposeAdoptedGenerationStore["withLease"],
        close: async () => {
          closed.count += 1;
        },
      }) as unknown as adoptionGeneration.LegacyComposeAdoptedGenerationStore
  );
  try {
    const target = await resolveTargetComposeProjectReadOnly({
      ctx: { cwd: root, cli: CLI_SPEC },
    });
    expect(target?.composeProject).toBe("original-adopted-stack");
    expect(target?.projectDir).toBe(join(root, ".hack"));
    expect(target?.hasLaunchEvidence).toBe(true);
    expect(closed.count).toBe(1);
  } finally {
    markerSpy.mockRestore();
    storeSpy.mockRestore();
  }
});

test.skipIf(!isAppleSilicon)(
  "CLI default-native protects hack open for a running authored Compose project and preserves stdout JSON error envelopes for protected Compose logs --json follow",
  async () => {
    // 1. Authored project (`hack.project.json`) with running Compose container:
    // `hack open --json` must stay on Compose instead of refusing on default-native.
    const authoredRoot = await mkdtemp(join(tmpdir(), "hack-authored-open-"));
    roots.push(authoredRoot);
    const authoredProject = join(authoredRoot, "app");
    const authoredHackDir = join(authoredProject, ".hack");
    const assetsDir = join(authoredRoot, "assets");
    const binDir = join(authoredRoot, "bin");
    await mkdir(authoredHackDir, { recursive: true });
    await mkdir(join(assetsDir, "native"), { recursive: true });
    await mkdir(binDir, { recursive: true });
    await Bun.write(
      join(authoredHackDir, "hack.project.json"),
      `${JSON.stringify({ schema_version: 1, name: "authored-open", services: { web: { image: "example/web:1" } } })}\n`
    );
    const expectedAuthoredName = await expectedNativeComposeProject({
      projectRoot: authoredProject,
      instance: null,
    });
    const fakeNative = join(assetsDir, "native", "hack-native");
    await Bun.write(fakeNative, "#!/bin/sh\nexit 99\n");
    await chmod(fakeNative, 0o755);
    const fakeDocker = join(binDir, "docker");
    await Bun.write(
      fakeDocker,
      `#!/bin/sh
if [ "$1" = "ps" ]; then
  case "$*" in
    *"label=com.docker.compose.project=${expectedAuthoredName}"*)
      printf '{"ID":"authored-open-123","State":"running","Labels":"com.docker.compose.project=${expectedAuthoredName},com.docker.compose.service=web"}\n'
      exit 0
      ;;
  esac
  exit 0
fi
exit 0
`
    );
    await chmod(fakeDocker, 0o755);
    const openProc = Bun.spawn(
      [
        process.execPath,
        join(import.meta.dir, "../index.ts"),
        "open",
        "--json",
      ],
      {
        cwd: authoredProject,
        env: privateCliEnv({
          root: authoredRoot,
          env: {
            PATH: `${binDir}:/usr/bin:/bin`,
            HACK_ASSETS_DIR: assetsDir,
            HACK_NO_INTERACTIVE: "1",
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
          },
        }),
        stdout: "pipe",
        stderr: "pipe",
        stdin: "ignore",
      }
    );
    const [, openStdout, openStderr] = await Promise.all([
      openProc.exited,
      new Response(openProc.stdout).text(),
      new Response(openProc.stderr).text(),
    ]);
    // Because no saved generation exists in this minimal fixture, open refuses
    // on saved-generation lookup — NOT on `requireNativeComposeBackend`.
    expect(openStdout).not.toContain(
      "Native project configuration currently requires the Compose backend"
    );
    expect(openStderr).not.toContain(
      "Native project configuration currently requires the Compose backend"
    );

    // 2. Protected Compose `hack logs --json` follow error writes JSON envelope
    // to stdout (matching explicit Compose), NOT stderr with empty stdout.
    const f = await createDefaultNativeCliFixture({
      composeYaml: "name: demo\nservices:\n  web:\n    image: example/web:1\n",
      dockerScript: `#!/bin/sh
if [ "$1" = "ps" ]; then
  case "$*" in
    *"label=com.docker.compose.project=demo"*)
      printf '{"ID":"running-logs-123","State":"running","Labels":"com.docker.compose.project=demo,com.docker.compose.service=web,com.docker.compose.project.working_dir=__PROJECT_DIR__"}\n'
      exit 0
      ;;
  esac
  exit 0
fi
exit 0
`,
    });

    const protectedLogs = await f.runCli([
      "logs",
      "--json",
      "--since",
      "not-a-valid-time",
    ]);
    const explicitComposeLogs = await f.runCli(
      ["logs", "--json", "--since", "not-a-valid-time"],
      { HACK_RUNTIME_BACKEND: "compose" }
    );
    expect(protectedLogs.exit).toBe(1);
    expect(explicitComposeLogs.exit).toBe(1);
    expect(protectedLogs.stdout.trim().length).toBeGreaterThan(0);
    const protectedEnvelope = JSON.parse(protectedLogs.stdout) as {
      ok: boolean;
      error?: { code?: string };
    };
    const explicitEnvelope = JSON.parse(explicitComposeLogs.stdout) as {
      ok: boolean;
      error?: { code?: string };
    };
    expect(protectedEnvelope.ok).toBe(false);
    expect(protectedEnvelope.error?.code).toBe("E_USAGE");
    expect(protectedEnvelope).toEqual(explicitEnvelope);
    expect(protectedLogs.stderr.trim()).toBe("");
  },
  60_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native fallback probes the fresh-launch overlay rather than a stopped launch's saved overlay and runs no up.before hooks on unreachable daemon",
  async () => {
    const hookSentinel = join(tmpdir(), `hack-hook-${crypto.randomUUID()}`);
    roots.push(hookSentinel);
    const f = await createDefaultNativeCliFixture({
      composeYaml:
        "name: demo\nservices:\n  web:\n    image: example/web:1\n    platform: linux/amd64\n",
      projectConfig: {
        lifecycle: {
          up: {
            before: [
              {
                name: "mark",
                command: `touch "${hookSentinel}"`,
              },
            ],
          },
        },
      },
      dockerScript: `#!/bin/sh
echo "DOCKER_HOST=$DOCKER_HOST :: $*" >> "__CALLS__"
if [ "$1" = "ps" ]; then
  # Stopped stack: confirm zero containers on the saved staging daemon.
  exit 0
fi
if [ "$1" = "version" ]; then
  if [ "$DOCKER_HOST" = "unix:///healthy-staging.sock" ]; then
    echo "27.0.0"
    exit 0
  fi
  echo "Cannot connect to the Docker daemon" >&2
  exit 1
fi
if [ "$1" = "compose" ] && [ "$2" = "version" ]; then
  echo "2.29.0"
  exit 0
fi
exit 0
`,
    });
    await Bun.write(
      join(f.project, ".hack/hack.env.staging.yaml"),
      [
        "version: 1",
        "environment: staging",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    DOCKER_HOST: unix:///healthy-staging.sock",
        "",
      ].join("\n")
    );
    await Bun.write(
      join(f.project, ".hack/hack.env.default.yaml"),
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    DOCKER_HOST: unix:///unreachable-default.sock",
        "",
      ].join("\n")
    );
    // Saved launch record from an earlier stopped staging run.
    await upsertProjectRuntimeStateEntry({
      projectDir: join(f.project, ".hack"),
      entry: {
        composeProject: "demo",
        launchBranch: null,
        launchComposeBase: "demo",
        envName: "staging",
        updatedAt: new Date().toISOString(),
      },
    });

    const up = await f.runCli(["up", "-d", "--json"]);
    expect(up.exit).toBe(1);
    expect(up.stderr).not.toContain(NATIVE_UNSUPPORTED_FALLBACK_NOTICE);
    expect(await Bun.file(hookSentinel).exists()).toBe(false);
    const body = JSON.parse(up.stdout) as {
      ok: boolean;
      error?: { code?: string; message?: string };
    };
    expect(body.ok).toBe(false);
    expect(body.error?.code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
    expect(body.error?.message).toContain(
      "Docker is not reachable for automatic Compose fallback"
    );
  },
  30_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native protects timed-out Docker observations when saved Compose launch evidence exists, ignores foreign checkouts, and uses the verified overlay target in status --json",
  async () => {
    // 1. Timed-out docker ps with saved Compose launch evidence stays on Compose.
    const fTimeout = await createDefaultNativeCliFixture({
      composeYaml: "name: demo\nservices:\n  web:\n    image: example/web:1\n",
      dockerScript: `#!/bin/sh
echo "$*" >> "__CALLS__"
if [ "$1" = "ps" ]; then
  exit 124
fi
if [ "$1" = "compose" ] && [ "$2" = "version" ]; then
  echo "2.29.0"
  exit 0
fi
exit 0
`,
    });
    await upsertProjectRuntimeStateEntry({
      projectDir: join(fTimeout.project, ".hack"),
      entry: {
        composeProject: "demo",
        launchBranch: null,
        launchComposeBase: "demo",
        envName: null,
        updatedAt: new Date().toISOString(),
      },
    });
    const timedOutDown = await fTimeout.runCli(["down"]);
    expect(timedOutDown.stderr).toContain("docker ps timed out");
    expect(await Bun.file(fTimeout.nativeCallsFile).exists()).toBe(false);

    // 2. Foreign checkout running container with the same Compose project name
    // does NOT switch this checkout away from default-native.
    const fForeign = await createDefaultNativeCliFixture({
      composeYaml: "name: demo\nservices:\n  web:\n    image: example/web:1\n",
      dockerScript: `#!/bin/sh
if [ "$1" = "ps" ]; then
  printf '{"ID":"foreign123","State":"running","Names":"demo-web-1","Status":"Up","Ports":"","Labels":"com.docker.compose.project=demo,com.docker.compose.service=web,com.docker.compose.project.working_dir=/tmp/some-other-checkout/.hack"}\n'
  exit 0
fi
exit 0
`,
    });
    const foreignStatus = await fForeign.runCli(["status", "--json"]);
    const foreignBody = JSON.parse(foreignStatus.stdout) as {
      data?: { engine?: string; engine_source?: string };
      engine?: string;
    };
    expect(foreignBody.data?.engine ?? foreignBody.engine).toBe("native");
    expect(foreignBody.data?.engine_source).toBe("default-native");

    // 3. `status --json` uses the verified saved-overlay Docker target so the
    // selected project row matches top-level `compose_project_running` even
    // when the shell daemon is unreachable.
    const fStatus = await createDefaultNativeCliFixture({
      composeYaml: "name: demo\nservices:\n  web:\n    image: example/web:1\n",
      dockerScript: `#!/bin/sh
echo "DOCKER_HOST=$DOCKER_HOST :: $*" >> "__CALLS__"
if [ "$DOCKER_HOST" != "unix:///staging-daemon.sock" ]; then
  echo "Cannot connect to the shell Docker daemon" >&2
  exit 1
fi
if [ "$1" = "ps" ]; then
  printf '{"ID":"staging123456","State":"running","Names":"saved-custom-stack-web-1","Status":"Up 3 minutes","Ports":"","Labels":"com.docker.compose.project=saved-custom-stack,com.docker.compose.service=web,com.docker.compose.project.working_dir=__PROJECT_DIR__"}\n'
  exit 0
fi
if [ "$1" = "inspect" ]; then
  printf '[{"Id":"staging123456","Config":{"Labels":{"com.docker.compose.project":"saved-custom-stack","com.docker.compose.service":"web","com.docker.compose.project.working_dir":"__PROJECT_DIR__"},"Image":"example/web:1"},"State":{"Status":"running","ExitCode":0,"StartedAt":"2026-01-01T00:00:00Z","Health":null},"Memory":0,"Mounts":[],"Tmpfs":null,"NetworkSettings":{"Networks":{}}}]\n'
  exit 0
fi
if [ "$1" = "info" ]; then
  echo "Docker Engine"
  exit 0
fi
exit 0
`,
    });
    await Bun.write(
      join(fStatus.project, ".hack/hack.env.staging.yaml"),
      [
        "version: 1",
        "environment: staging",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    DOCKER_HOST: unix:///staging-daemon.sock",
        "",
      ].join("\n")
    );
    await upsertProjectRuntimeStateEntry({
      projectDir: join(fStatus.project, ".hack"),
      entry: {
        composeProject: "saved-custom-stack",
        launchBranch: null,
        launchComposeBase: "saved-custom-stack",
        envName: "staging",
        updatedAt: new Date().toISOString(),
      },
    });
    const overlayStatus = await fStatus.runCli(["status", "--json"]);
    expect(overlayStatus.exit).toBe(0);
    const parsedStatus = JSON.parse(overlayStatus.stdout) as {
      engine: string;
      engine_source: string;
      engine_reason: string;
      runtime_ok: boolean;
      projects: {
        name: string;
        status: string;
        engine: string;
        engine_source: string;
        engine_reason: string;
        runtime?: { project?: string; services?: { service: string }[] } | null;
      }[];
    };
    expect(parsedStatus.engine).toBe("compose");
    expect(parsedStatus.engine_source).toBe("default-compose");
    expect(parsedStatus.engine_reason).toBe("compose_project_running");
    expect(parsedStatus.runtime_ok).toBe(true);
    const demoRow = parsedStatus.projects.find((p) => p.name === "demo");
    expect(demoRow).toBeDefined();
    expect(demoRow?.status).toBe("running");
    expect(demoRow?.engine).toBe("compose");
    expect(demoRow?.engine_source).toBe("default-compose");
    expect(demoRow?.engine_reason).toBe("compose_project_running");
    expect(demoRow?.runtime?.project).toBe("saved-custom-stack");
  },
  60_000
);

const createAuthoredFixture = async (dockerReachable: boolean) => {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "hack-engine-authored-detach-"))
  );
  roots.push(root);
  const project = join(root, "app");
  const hackDir = join(project, ".hack");
  const assetsDir = join(root, "assets");
  const nativeHome = join(root, "native-home");
  const binDir = join(root, "bin");
  const callsFile = join(root, "docker-calls.log");
  const nativePlanCallsFile = join(root, "native-plan-calls.log");
  const nativeUnexpectedFile = join(root, "native-unexpected.log");
  await mkdir(project, { recursive: true, mode: 0o700 });
  await mkdir(hackDir, { recursive: true, mode: 0o700 });
  await mkdir(join(assetsDir, "native"), { recursive: true });
  await mkdir(nativeHome, { recursive: true, mode: 0o700 });
  await mkdir(binDir, { recursive: true });
  const authoredSource = {
    schema_version: 1,
    name: "authored-detach-demo",
    source: { root: ".", mode: "host-mounted" },
    worktree: { inherit_local: false, auto_branch: false },
    services: {
      web: { image: "fixture/web:1" },
    },
  };
  await Bun.write(
    join(hackDir, "hack.project.json"),
    `${JSON.stringify(authoredSource, null, 2)}\n`
  );
  const fakeCompiler = join(root, "hack-config-compiler");
  await Bun.write(
    fakeCompiler,
    `#!${process.execPath}
const protocol = {
  transport_version: 1,
  authored_version: 1,
  plan_version: 1,
  resolve_version: 1,
  local_version: 1,
  env_plan_version: 1,
  routing_plan_version: 1,
  host_env_plan_version: 1,
  endpoint_plan_version: 1,
};
if (process.argv[2] === "--protocol") {
  console.log(JSON.stringify(protocol));
  process.exit(0);
}
const operation = process.argv[2];
const raw = await Bun.stdin.text();
const request = operation === "compile" ? {} : JSON.parse(raw);
const source = ${JSON.stringify(authoredSource)};
const plan = {
  plan_version: 1,
  name: source.name,
  source: source.source,
  selected_profiles: [],
  services: { web: source.services.web },
  jobs: {},
  environment: {},
  storage: {},
  worktree: { inherit_local: false, auto_branch: false },
};
const result = {
  transport_version: 1,
  ok: true,
  semantic_hash: "c".repeat(64),
  declared_workloads: { web: "service" },
  plan,
};
if (operation !== "compile") {
  result.local_resolution = {
    overlay: request.explicit_overlay ?? null,
    origin: request.explicit_overlay === undefined ? "project" : "explicit",
    auto_branch: false,
    inherit_local: false,
    resolution_hash: "d".repeat(64),
  };
  if (request.branch !== undefined) {
    result.routing_resolution = {
      domain: "hack.local",
      domain_origin: "default",
      branch: request.branch,
      project_origin: "https://" + request.branch + ".authored-detach-demo.hack.local",
      aliases: {},
      oauth_alias: null,
      open_preference: "auto",
      open_preference_origin: "default",
      open_origin: "https://" + request.branch + ".authored-detach-demo.hack.local",
      routes: {},
    };
  }
}
if (operation === "plan") {
  result.environment_plan = {
    plan_version: 1,
    overlay: request.env_metadata?.overlay ?? null,
    overlay_exists: request.env_metadata?.overlay_exists ?? false,
    complete: true,
    workloads: { web: {} },
    warnings: [],
    diagnostics: [],
  };
}
console.log(JSON.stringify(result));
`
  );
  await chmod(fakeCompiler, 0o755);
  const fakeNative = join(assetsDir, "native", "hack-native");
  const nativeCallsFile = join(root, "native-calls.log");
  await Bun.write(
    fakeNative,
    `#!${process.execPath}
${nativeSetupScriptReply()}
import { appendFile } from "node:fs/promises";
const args = process.argv.slice(2);
await appendFile(${JSON.stringify(nativeCallsFile)}, args.join(" ") + "\\n");
if (args.includes("graph") && args.includes("native") && args.includes("plan")) {
  await Bun.write(${JSON.stringify(nativePlanCallsFile)}, args.join(" ") + "\\n");
  console.error(JSON.stringify({ code: "native_graph_subset" }));
  process.exit(1);
}
if (args.includes("graph") && args.includes("status")) {
  console.log(JSON.stringify({ protocol_version: 1, services: [], running: false }));
  process.exit(0);
}
await Bun.write(${JSON.stringify(nativeUnexpectedFile)}, args.join(" ") + "\\n");
process.exit(99);
`
  );
  await chmod(fakeNative, 0o755);
  const engineStateFile = join(root, "docker-engine-state.json");
  const engineStateBFile = join(root, "docker-engine-state-b.json");
  const wrongDaemonFile = join(root, "wrong-daemon.flag");
  const failInfoFile = join(root, "fail-info.flag");
  const failInfoAfterComposeUpFile = join(
    root,
    "fail-info-after-compose-up.flag"
  );
  const failReadinessInspectFile = join(root, "fail-readiness-inspect.flag");
  const revertToDaemonAOnReadinessFailFile = join(
    root,
    "revert-to-a-on-readiness-fail.flag"
  );
  const revertToDaemonAAfterComposeUpFile = join(
    root,
    "revert-to-a-after-compose-up.flag"
  );
  const revertToDaemonAAfterReadinessFile = join(
    root,
    "revert-to-a-after-readiness.flag"
  );
  const swapAfterFirstInfoFile = join(root, "swap-after-first-info.flag");
  const swapOnComposeUpFile = join(root, "swap-on-compose-up.flag");
  const fakeDocker = join(binDir, "docker");
  await Bun.write(
    fakeDocker,
    dockerReachable
      ? `#!${process.execPath}
import { appendFile, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
const args = process.argv.slice(2);
await appendFile(${JSON.stringify(callsFile)}, args.join(" ") + "\\n");
const engineFileA = ${JSON.stringify(engineStateFile)};
const engineFileB = ${JSON.stringify(engineStateBFile)};
const wrongDaemonFlag = ${JSON.stringify(wrongDaemonFile)};
const failInfoFlag = ${JSON.stringify(failInfoFile)};
const failInfo = await Bun.file(failInfoFlag).exists();
const failInfoAfterComposeUp = ${JSON.stringify(failInfoAfterComposeUpFile)};
const failReadinessInspect = ${JSON.stringify(failReadinessInspectFile)};
const revertToDaemonAOnReadinessFail = ${JSON.stringify(revertToDaemonAOnReadinessFailFile)};
const revertToDaemonAAfterComposeUp = ${JSON.stringify(revertToDaemonAAfterComposeUpFile)};
const revertToDaemonAAfterReadiness = ${JSON.stringify(revertToDaemonAAfterReadinessFile)};
const swapAfterFirstInfo = ${JSON.stringify(swapAfterFirstInfoFile)};
const swapOnComposeUp = ${JSON.stringify(swapOnComposeUpFile)};
let selectedContext = null;
if (process.env.DOCKER_CONFIG) {
  const cfgPath = join(resolve(process.cwd(), process.env.DOCKER_CONFIG), "config.json");
  if (await Bun.file(cfgPath).exists()) {
    const parsed = await Bun.file(cfgPath).json().catch(() => ({}));
    if (parsed.currentContext === "ctx-a" || parsed.currentContext === "ctx-b") {
      selectedContext = parsed.currentContext;
    }
  }
}
let wrongDaemon =
  selectedContext !== null
    ? selectedContext === "ctx-b"
    : await Bun.file(wrongDaemonFlag).exists();
if (args[0] === "version") {
  console.log("27.1.0");
  process.exit(0);
}
if (args[0] === "info") {
  if (failInfo && args.includes("{{.ID}}")) {
    console.error("simulated docker info timeout");
    process.exit(124);
  }
  const daemonId = wrongDaemon
    ? "daemon-b-authored-id"
    : "daemon-a-authored-id";
  if (args.includes("{{.ID}}")) {
    console.log(daemonId);
    if (!wrongDaemon && (await Bun.file(swapAfterFirstInfo).exists())) {
      await rm(swapAfterFirstInfo, { force: true });
      await Bun.write(wrongDaemonFlag, "1\\n");
    }
  } else if (args.includes("{{json .ID}}")) {
    console.log(JSON.stringify(daemonId));
  } else {
    console.log("Docker Engine");
  }
  process.exit(0);
}
if (args[0] === "compose" && args[1] === "version") {
  console.log("2.29.0");
  process.exit(0);
}
if (args[0] === "compose") {
  if (args.includes("up")) {
    if (!wrongDaemon && (await Bun.file(swapOnComposeUp).exists())) {
      await rm(swapOnComposeUp, { force: true });
      await Bun.write(wrongDaemonFlag, "1\\n");
      wrongDaemon = true;
    }
    if (await Bun.file(failInfoAfterComposeUp).exists()) {
      await rm(failInfoAfterComposeUp, { force: true });
      await Bun.write(failInfoFlag, "1\\n");
    }
    const targetEngineFile = wrongDaemon ? engineFileB : engineFileA;
    const composePath = args[args.indexOf("-f") + 1];
    const doc = await Bun.file(composePath).json();
    await Bun.write(targetEngineFile, JSON.stringify({ ...doc, composePath }));
    if (wrongDaemon && (await Bun.file(revertToDaemonAAfterComposeUp).exists())) {
      await rm(revertToDaemonAAfterComposeUp, { force: true });
      await rm(wrongDaemonFlag, { force: true });
    }
    process.exit(0);
  }
  if (args.includes("down")) {
    const targetEngineFile = wrongDaemon ? engineFileB : engineFileA;
    await rm(targetEngineFile, { force: true });
    process.exit(0);
  }
  process.exit(0);
}
const activeEngineFile = wrongDaemon ? engineFileB : engineFileA;
if (args[0] === "ps") {
  if (await Bun.file(activeEngineFile).exists()) {
    const doc = await Bun.file(activeEngineFile).json();
    const workingDir = doc.composePath.slice(0, doc.composePath.lastIndexOf("/"));
    const labels = [
      "com.docker.compose.project=" + doc.name,
      "com.docker.compose.service=web",
      "com.docker.compose.project.working_dir=" + workingDir,
    ].join(",");
    console.log(
      JSON.stringify({
        ID: "c".repeat(64),
        State: "running",
        Names: doc.name + "-web-1",
        Status: "Up 1 minute",
        Ports: "",
        Labels: labels,
      })
    );
  }
  process.exit(0);
}
if (args[0] === "inspect") {
  if (await Bun.file(activeEngineFile).exists()) {
    const doc = await Bun.file(activeEngineFile).json();
    const workingDir = doc.composePath.slice(0, doc.composePath.lastIndexOf("/"));
    console.log(
      JSON.stringify([
        {
          Id: "c".repeat(64),
          Config: {
            Labels: {
              "com.docker.compose.project": doc.name,
              "com.docker.compose.service": "web",
              "com.docker.compose.project.working_dir": workingDir,
            },
            Image: "sha256:" + "a".repeat(64),
          },
          State: {
            Status: "running",
            ExitCode: 0,
            StartedAt: "2026-01-01T00:00:00Z",
            Health: null,
          },
          Memory: 0,
          Mounts: [],
          Tmpfs: null,
          NetworkSettings: { Networks: {} },
        },
      ])
    );
  } else {
    console.log("[]");
  }
  process.exit(0);
}
if (args[1] === "ls") {
  if (await Bun.file(activeEngineFile).exists()) {
    const doc = await Bun.file(activeEngineFile).json();
    if (args[0] === "container") {
      console.log(
        JSON.stringify({
          id: "c".repeat(64),
          name: doc.name + "-web-1",
          project: doc.name,
        })
      );
    }
    if (args[0] === "network") {
      console.log(
        JSON.stringify({
          id: "d".repeat(64),
          name: doc.name + "_default",
          project: doc.name,
        })
      );
      if (wrongDaemon && (await Bun.file(revertToDaemonAAfterReadiness).exists())) {
        const remaining = Number(
          (await Bun.file(revertToDaemonAAfterReadiness).text()).trim() || "1"
        );
        if (remaining <= 1) {
          await rm(revertToDaemonAAfterReadiness, { force: true });
          await rm(wrongDaemonFlag, { force: true });
        } else {
          await Bun.write(revertToDaemonAAfterReadiness, String(remaining - 1));
        }
      }
    }
  }
  process.exit(0);
}
if (args[0] === "container" && args[1] === "inspect" && (await Bun.file(activeEngineFile).exists())) {
  if (await Bun.file(failReadinessInspect).exists()) {
    if (await Bun.file(revertToDaemonAOnReadinessFail).exists()) {
      await rm(revertToDaemonAOnReadinessFail, { force: true });
      await rm(wrongDaemonFlag, { force: true });
    }
    console.error("simulated container inspect failure");
    process.exit(1);
  }
  const doc = await Bun.file(activeEngineFile).json();
  const labels = doc.services.web.labels;
  console.log(
    JSON.stringify({
      id: "c".repeat(64),
      name: "/" + doc.name + "-web-1",
      project: doc.name,
      version: "1",
      instance: doc.name,
      owner: labels["io.hack.native-config.owner"],
      generation: labels["io.hack.native-config.generation"],
      service: "web",
      oneoff: "False",
      state: "running",
      exitCode: 0,
      health: null,
      networks: {
        [doc.name + "_default"]: {
          NetworkID: "d".repeat(64),
          Aliases: [doc.name + "-web-1", "web"],
        },
      },
    })
  );
  process.exit(0);
}
if (args[0] === "network" && args[1] === "inspect" && (await Bun.file(activeEngineFile).exists())) {
  const doc = await Bun.file(activeEngineFile).json();
  const labels = doc.networks.default.labels;
  console.log(
    JSON.stringify({
      id: "d".repeat(64),
      name: doc.name + "_default",
      project: doc.name,
      version: "1",
      instance: doc.name,
      owner: labels["io.hack.native-config.owner"],
      driver: "bridge",
      internal: false,
      containers: { ["c".repeat(64)]: {} },
    })
  );
  process.exit(0);
}
process.exit(0);
`
      : `#!/bin/sh
echo "$*" >> "${callsFile}"
if [ "$1" = "ps" ]; then
  exit 0
fi
echo "Cannot connect to the Docker daemon" >&2
exit 1
`
  );
  await chmod(fakeDocker, 0o755);
  const runCli = async (
    args: readonly string[],
    extraEnv: Readonly<Record<string, string>> = {}
  ) => {
    const child = Bun.spawn(
      [process.execPath, join(import.meta.dir, "../index.ts"), ...args],
      {
        cwd: project,
        env: privateCliEnv({
          root,
          env: {
            PATH: `${binDir}:/usr/bin:/bin`,
            HACK_ASSETS_DIR: assetsDir,
            HACK_NATIVE_HOME: nativeHome,
            HACK_CONFIG_COMPILER_BINARY: fakeCompiler,
            HACK_NO_INTERACTIVE: "1",
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
            ...extraEnv,
          },
        }),
        stdout: "pipe",
        stderr: "pipe",
        stdin: "ignore",
      }
    );
    const [exit, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    return { exit, stdout, stderr };
  };
  return {
    root,
    project,
    hackDir,
    callsFile,
    engineStateFile,
    engineStateBFile,
    nativeCallsFile,
    nativePlanCallsFile,
    nativeUnexpectedFile,
    wrongDaemonFile,
    failInfoFile,
    failInfoAfterComposeUpFile,
    failReadinessInspectFile,
    revertToDaemonAOnReadinessFailFile,
    revertToDaemonAAfterComposeUpFile,
    revertToDaemonAAfterReadinessFile,
    swapAfterFirstInfoFile,
    swapOnComposeUpFile,
    runCli,
  };
};

test.skipIf(!isAppleSilicon)(
  "CLI default-native detached authored hack up -d probes Docker and falls back to Compose when reachable",
  async () => {
    // 1. Foreground authored `hack up` (no -d / --json) must not announce
    //    Compose fallback and then fail with E_USAGE.
    const foreground = await createAuthoredFixture(true);
    const upForeground = await foreground.runCli(["up"]);
    expect(upForeground.exit).toBe(1);
    expect(upForeground.stderr).not.toContain(
      NATIVE_UNSUPPORTED_FALLBACK_NOTICE
    );
    expect(upForeground.stdout + upForeground.stderr).toContain(
      "E_NATIVE_PROJECT_UNSUPPORTED"
    );
    expect(upForeground.stdout + upForeground.stderr).not.toContain("E_USAGE");
    expect(upForeground.stdout + upForeground.stderr).not.toContain(
      "whole-project detached startup"
    );
    const fgDockerCalls = (await Bun.file(foreground.callsFile).exists())
      ? await readFile(foreground.callsFile, "utf8")
      : "";
    expect(fgDockerCalls).not.toContain("version --format");

    // 2. Detached authored `hack up -d --json` probes Docker, falls back to
    //    Compose, and completes Compose startup cleanly.
    const reachable = await createAuthoredFixture(true);
    const upReachable = await reachable.runCli(["up", "-d", "--json"]);
    expect({
      exit: upReachable.exit,
      stdout: upReachable.stdout,
      stderr: upReachable.stderr,
    }).toMatchObject({ exit: 0 });
    expect(upReachable.stderr).toContain(NATIVE_UNSUPPORTED_FALLBACK_NOTICE);
    expect(upReachable.stderr).not.toContain(
      "Docker is not reachable for automatic Compose fallback"
    );
    const upReachableBody = JSON.parse(upReachable.stdout) as { ok?: boolean };
    expect(upReachableBody.ok).toBe(true);
    const reachableCalls = await readFile(reachable.callsFile, "utf8");
    expect(reachableCalls).toContain("version --format");
    expect(reachableCalls).toContain("compose version --short");
    expect(reachableCalls).toContain("up -d");
    expect(await Bun.file(reachable.nativePlanCallsFile).exists()).toBe(true);
    expect(await Bun.file(reachable.nativeUnexpectedFile).exists()).toBe(false);

    // Register the authored project so `hack status --json` projects its
    // registered row under running-Compose protection.
    const registryDir = join(reachable.root, "user-home", ".hack");
    await mkdir(registryDir, { recursive: true, mode: 0o700 });
    await Bun.write(
      join(registryDir, "projects.json"),
      `${JSON.stringify(
        {
          version: 1,
          projects: [
            {
              id: "authored-detach-demo-id",
              name: "authored-detach-demo",
              repoRoot: reachable.project,
              projectDir: reachable.hackDir,
              projectDirName: ".hack",
              createdAt: "2026-01-01T00:00:00.000Z",
              lastSeenAt: "2026-01-01T00:00:00.000Z",
            },
          ],
        },
        null,
        2
      )}\n`
    );
    const expectedComposeProject = await expectedNativeComposeProject({
      projectRoot: reachable.project,
      instance: null,
    });

    // 3. Protected `status --json` on a running registered authored Compose
    //    project reports verified Compose observation (not backend: "native").
    const statusRunning = await reachable.runCli(["status", "--json"]);
    expect(statusRunning.exit).toBe(0);
    const statusRunningBody = JSON.parse(statusRunning.stdout) as {
      engine?: string;
      engine_source?: string;
      engine_reason?: string;
      runtime_ok?: boolean;
      projects?: Array<{
        name?: string;
        backend?: string;
        state?: string;
        state_reason?: string | null;
        status?: string;
        runtime_status?: string;
        engine?: string;
        engine_reason?: string;
        compose_project?: string | null;
        services?: Array<{ name?: string; state?: string }>;
      }>;
    };
    expect(statusRunningBody.engine).toBe("compose");
    expect(statusRunningBody.engine_source).toBe("default-compose");
    expect(statusRunningBody.engine_reason).toBe("compose_project_running");
    expect(statusRunningBody.runtime_ok).toBe(true);
    const runningRow = statusRunningBody.projects?.find(
      (row) => row.name === "authored-detach-demo"
    );
    expect(runningRow).toMatchObject({
      name: "authored-detach-demo",
      backend: "compose",
      state: "running",
      state_reason: null,
      status: "running",
      runtime_status: "running",
      engine: "compose",
      engine_reason: "compose_project_running",
      compose_project: expectedComposeProject,
    });
    expect(
      runningRow?.services?.some(
        (svc) => svc.name === "web" && svc.state === "running"
      )
    ).toBe(true);

    // 4. Empty listing from a different daemon while the saved authored
    //    Compose generation is active stays on Compose as unverified (never
    //    switching to default-native).
    const nativeCallsBeforeWrongDaemon = await readFile(
      reachable.nativeCallsFile,
      "utf8"
    );
    await Bun.write(reachable.wrongDaemonFile, "1\n");
    const statusWrongDaemon = await reachable.runCli(["status", "--json"]);
    expect(statusWrongDaemon.exit).toBe(0);
    const statusWrongBody = JSON.parse(statusWrongDaemon.stdout) as {
      engine?: string;
      engine_source?: string;
      engine_reason?: string;
      runtime_ok?: boolean;
      projects?: Array<{
        name?: string;
        backend?: string;
        state?: string;
        state_reason?: string | null;
        status?: string;
        runtime_status?: string;
        engine?: string;
        engine_reason?: string;
      }>;
    };
    expect(statusWrongBody.engine).toBe("compose");
    expect(statusWrongBody.engine_source).toBe("default-compose");
    expect(statusWrongBody.engine_reason).toBe("compose_launch_unverified");
    expect(statusWrongBody.runtime_ok).toBe(false);
    expect(
      statusWrongBody.projects?.find(
        (row) => row.name === "authored-detach-demo"
      )
    ).toMatchObject({
      name: "authored-detach-demo",
      backend: "compose",
      state: "unknown",
      state_reason: "observation-unavailable",
      status: "unknown",
      runtime_status: "unknown",
      engine: "compose",
      engine_reason: "compose_launch_unverified",
    });
    expect(await readFile(reachable.nativeCallsFile, "utf8")).toBe(
      nativeCallsBeforeWrongDaemon
    );

    // 4b. Running `hack down --json` (or `--recover`) against daemon B while
    //     daemon A still holds the stack must refuse before `compose down`,
    //     leave daemon A's stack intact, and keep subsequent `status --json`
    //     protected on Compose (never switching to default-native).
    const dockerCallsBeforeWrongDown = await readFile(
      reachable.callsFile,
      "utf8"
    );
    const downWrongDaemon = await reachable.runCli(["down", "--json"]);
    expect(downWrongDaemon.exit).toBe(1);
    const downWrongBody = JSON.parse(downWrongDaemon.stdout) as {
      ok?: boolean;
      data?: { status?: string };
      error?: { code?: string; message?: string };
    };
    expect(downWrongBody.ok).toBe(false);
    expect(downWrongBody.data?.status).toBeUndefined();
    expect(downWrongBody.error?.code).toBe("E_USAGE");
    expect(downWrongBody.error?.message).toContain("different Docker daemon");

    const downWrongRecover = await reachable.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downWrongRecover.exit).toBe(1);
    expect((JSON.parse(downWrongRecover.stdout) as { ok?: boolean }).ok).toBe(
      false
    );

    const downWrongHost = await reachable.runCli(["down", "--json"], {
      DOCKER_HOST: "unix:///nonexistent/daemon-b.sock",
    });
    expect(downWrongHost.exit).toBe(1);
    expect(
      (
        JSON.parse(downWrongHost.stdout) as {
          ok?: boolean;
          error?: { message?: string };
        }
      ).error?.message
    ).toContain("different Docker connection settings");

    const wrongDownDockerDelta = (
      await readFile(reachable.callsFile, "utf8")
    ).slice(dockerCallsBeforeWrongDown.length);
    expect(wrongDownDockerDelta).not.toContain("down --remove-orphans");
    expect(await Bun.file(reachable.engineStateFile).exists()).toBe(true);

    const statusStillProtected = await reachable.runCli(["status", "--json"]);
    expect(statusStillProtected.exit).toBe(0);
    const statusStillProtectedBody = JSON.parse(
      statusStillProtected.stdout
    ) as {
      engine?: string;
      engine_source?: string;
      engine_reason?: string;
      runtime_ok?: boolean;
      projects?: Array<{
        name?: string;
        backend?: string;
        state?: string;
        state_reason?: string | null;
      }>;
    };
    expect(statusStillProtectedBody.engine).toBe("compose");
    expect(statusStillProtectedBody.engine_source).toBe("default-compose");
    expect(statusStillProtectedBody.engine_reason).toBe(
      "compose_launch_unverified"
    );
    expect(statusStillProtectedBody.runtime_ok).toBe(false);
    expect(
      statusStillProtectedBody.projects?.find(
        (row) => row.name === "authored-detach-demo"
      )
    ).toMatchObject({
      name: "authored-detach-demo",
      backend: "compose",
      state: "unknown",
      state_reason: "observation-unavailable",
    });
    expect(await readFile(reachable.nativeCallsFile, "utf8")).toBe(
      nativeCallsBeforeWrongDaemon
    );

    // Switch back to the launching daemon, cleanly stop the Compose stack,
    // and verify subsequent status returns to default-native.
    await rm(reachable.wrongDaemonFile, { force: true });
    const downRes = await reachable.runCli(["down", "--json"]);
    expect(downRes.exit).toBe(0);
    expect(
      (
        JSON.parse(downRes.stdout) as {
          ok?: boolean;
          data?: { status?: string };
        }
      ).data?.status
    ).toBe("stopped");
    expect(await Bun.file(reachable.engineStateFile).exists()).toBe(false);
    const statusAfterDown = await reachable.runCli(["status", "--json"]);
    const statusAfterDownBody = JSON.parse(statusAfterDown.stdout) as {
      data?: { engine?: string; engine_source?: string };
      engine?: string;
      engine_source?: string;
    };
    expect(statusAfterDownBody.data?.engine ?? statusAfterDownBody.engine).toBe(
      "native"
    );
    expect(
      statusAfterDownBody.data?.engine_source ??
        statusAfterDownBody.engine_source
    ).toBe("default-native");

    // 5. Detached authored `hack up -d --json` refuses without fallback when
    //    Docker is unreachable.
    const unreachable = await createAuthoredFixture(false);
    const upUnreachable = await unreachable.runCli(["up", "-d", "--json"]);
    expect(upUnreachable.exit).toBe(1);
    expect(upUnreachable.stderr).not.toContain(
      NATIVE_UNSUPPORTED_FALLBACK_NOTICE
    );
    const unreachableBody = JSON.parse(upUnreachable.stdout) as {
      ok: boolean;
      error?: { code?: string; message?: string };
    };
    expect(unreachableBody.ok).toBe(false);
    expect(unreachableBody.error?.code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
    expect(unreachableBody.error?.message).toContain(
      "Docker is not reachable for automatic Compose fallback"
    );
    expect(await Bun.file(unreachable.nativePlanCallsFile).exists()).toBe(true);
    expect(await Bun.file(unreachable.nativeUnexpectedFile).exists()).toBe(
      false
    );
  },
  120_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native authored Compose launch identity aligns DOCKER_CONFIG cwd and refuses pre-effect probe failure",
  async () => {
    // 6. Relative DOCKER_CONFIG resolves from the checkout root (matching
    //    Compose execution) for launch identity capture, protected status, and
    //    down verification — never from `<checkout>/.hack`.
    const rel = await createAuthoredFixture(true);
    const relRootCfg = join(rel.project, "rel-docker-config");
    const relHackCfg = join(rel.hackDir, "rel-docker-config");
    await mkdir(relRootCfg, { recursive: true, mode: 0o700 });
    await mkdir(relHackCfg, { recursive: true, mode: 0o700 });
    await Bun.write(
      join(relRootCfg, "config.json"),
      `${JSON.stringify({ currentContext: "ctx-a" })}\n`
    );
    await Bun.write(
      join(relHackCfg, "config.json"),
      `${JSON.stringify({ currentContext: "ctx-b" })}\n`
    );
    const relEnv = { DOCKER_CONFIG: "rel-docker-config" };
    const upRel = await rel.runCli(["up", "-d", "--json"], relEnv);
    expect({
      exit: upRel.exit,
      stdout: upRel.stdout,
      stderr: upRel.stderr,
    }).toMatchObject({ exit: 0 });
    expect((JSON.parse(upRel.stdout) as { ok?: boolean }).ok).toBe(true);
    expect(await Bun.file(rel.engineStateFile).exists()).toBe(true);

    // Switch the checkout's relative DOCKER_CONFIG context to daemon B while
    // daemon A still runs the stack: status must stay protected on Compose and
    // down must refuse instead of matching `.hack/rel-docker-config`.
    await Bun.write(
      join(relRootCfg, "config.json"),
      `${JSON.stringify({ currentContext: "ctx-b" })}\n`
    );
    const statusRelWrong = await rel.runCli(["status", "--json"], relEnv);
    expect(statusRelWrong.exit).toBe(0);
    const statusRelWrongBody = JSON.parse(statusRelWrong.stdout) as {
      engine?: string;
      engine_source?: string;
      engine_reason?: string;
      runtime_ok?: boolean;
    };
    expect(statusRelWrongBody.engine).toBe("compose");
    expect(statusRelWrongBody.engine_source).toBe("default-compose");
    expect(statusRelWrongBody.engine_reason).toBe("compose_launch_unverified");
    expect(statusRelWrongBody.runtime_ok).toBe(false);

    const relCallsBeforeWrongDown = await readFile(rel.callsFile, "utf8");
    const downRelWrong = await rel.runCli(["down", "--json"], relEnv);
    expect(downRelWrong.exit).toBe(1);
    const downRelWrongBody = JSON.parse(downRelWrong.stdout) as {
      ok?: boolean;
      error?: { code?: string; message?: string };
    };
    expect(downRelWrongBody.ok).toBe(false);
    expect(downRelWrongBody.error?.code).toBe("E_USAGE");
    expect(downRelWrongBody.error?.message).toContain(
      "different Docker connection settings"
    );
    expect(
      (await readFile(rel.callsFile, "utf8")).slice(
        relCallsBeforeWrongDown.length
      )
    ).not.toContain("down --remove-orphans");
    expect(await Bun.file(rel.engineStateFile).exists()).toBe(true);

    // Restore checkout context to daemon A and verify down succeeds cleanly.
    await Bun.write(
      join(relRootCfg, "config.json"),
      `${JSON.stringify({ currentContext: "ctx-a" })}\n`
    );
    const downRelRight = await rel.runCli(["down", "--json"], relEnv);
    expect(downRelRight.exit).toBe(0);
    expect(
      (
        JSON.parse(downRelRight.stdout) as {
          ok?: boolean;
          data?: { status?: string };
        }
      ).data?.status
    ).toBe("stopped");
    expect(await Bun.file(rel.engineStateFile).exists()).toBe(false);

    // 7. A transient `docker info --format {{.ID}}` failure refuses before
    //    `compose up` starts any containers and never persists `unverified`, so
    //    a subsequent retry starts and stops cleanly without stranding a stack.
    const transient = await createAuthoredFixture(true);
    await Bun.write(transient.failInfoFile, "1\n");
    const upTransientFail = await transient.runCli(["up", "-d", "--json"]);
    expect(upTransientFail.exit).toBe(1);
    const upTransientFailBody = JSON.parse(upTransientFail.stdout) as {
      ok?: boolean;
      error?: { code?: string; message?: string };
    };
    expect(upTransientFailBody.ok).toBe(false);
    expect(upTransientFailBody.error?.code).toBe("E_USAGE");
    expect(upTransientFailBody.error?.message).toContain(
      "Could not verify the Docker daemon before starting this copy after two attempts"
    );
    expect(await Bun.file(transient.engineStateFile).exists()).toBe(false);
    expect(await readFile(transient.callsFile, "utf8")).not.toContain("up -d");
    const transientRuntimeStatePath = join(
      transient.hackDir,
      ".internal",
      "runtime-state.json"
    );
    const transientRuntimeStateText = (await Bun.file(
      transientRuntimeStatePath
    ).exists())
      ? await readFile(transientRuntimeStatePath, "utf8")
      : "";
    expect(transientRuntimeStateText).not.toContain("unverified");

    // Once the probe recovers, retry starts and stops cleanly.
    await rm(transient.failInfoFile, { force: true });
    const upTransientRetry = await transient.runCli(["up", "-d", "--json"]);
    expect({
      exit: upTransientRetry.exit,
      stdout: upTransientRetry.stdout,
      stderr: upTransientRetry.stderr,
    }).toMatchObject({ exit: 0 });
    expect((JSON.parse(upTransientRetry.stdout) as { ok?: boolean }).ok).toBe(
      true
    );
    expect(await Bun.file(transient.engineStateFile).exists()).toBe(true);
    const downTransient = await transient.runCli(["down", "--json"]);
    expect(downTransient.exit).toBe(0);
    expect(
      (
        JSON.parse(downTransient.stdout) as {
          ok?: boolean;
          data?: { status?: string };
        }
      ).data?.status
    ).toBe("stopped");
    expect(await Bun.file(transient.engineStateFile).exists()).toBe(false);
  },
  120_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native authored Compose catches same-endpoint daemon replacement before dispatch and before commit",
  async () => {
    // 8a. Daemon replacement behind the same Docker endpoint (connection
    //     settings unchanged) after initial capture and before Compose
    //     dispatch must refuse before `compose up` starts any containers.
    const swapBeforeDispatch = await createAuthoredFixture(true);
    await Bun.write(swapBeforeDispatch.swapAfterFirstInfoFile, "1\n");
    const upSwapBeforeDispatch = await swapBeforeDispatch.runCli([
      "up",
      "-d",
      "--json",
    ]);
    expect(upSwapBeforeDispatch.exit).toBe(1);
    const upSwapBeforeDispatchBody = JSON.parse(
      upSwapBeforeDispatch.stdout
    ) as {
      ok?: boolean;
      data?: { status?: string };
      error?: { code?: string; message?: string };
    };
    expect(upSwapBeforeDispatchBody.ok).toBe(false);
    expect(upSwapBeforeDispatchBody.data?.status).toBeUndefined();
    expect(upSwapBeforeDispatchBody.error?.code).toBe("E_USAGE");
    expect(upSwapBeforeDispatchBody.error?.message).toContain(
      "different Docker daemon"
    );
    expect(await readFile(swapBeforeDispatch.callsFile, "utf8")).not.toContain(
      "up -d"
    );
    expect(await Bun.file(swapBeforeDispatch.engineStateFile).exists()).toBe(
      false
    );
    expect(await Bun.file(swapBeforeDispatch.engineStateBFile).exists()).toBe(
      false
    );

    // 8b. Daemon replacement behind the same Docker endpoint right at
    //     `compose up` (putting the stack on daemon B while daemon A was
    //     captured) must fail finalization before committing the generation,
    //     never report `ready`, refuse `down` on both daemon B and daemon A,
    //     and keep `status --json` protected on Compose rather than switching
    //     to default-native while daemon B still holds the stack.
    const swapOnUp = await createAuthoredFixture(true);
    await Bun.write(swapOnUp.swapOnComposeUpFile, "1\n");
    const upSwapOnUp = await swapOnUp.runCli(["up", "-d", "--json"]);
    expect(upSwapOnUp.exit).toBe(1);
    const upSwapOnUpBody = JSON.parse(upSwapOnUp.stdout) as {
      ok?: boolean;
      data?: { status?: string };
      error?: { code?: string; message?: string };
    };
    expect(upSwapOnUpBody.ok).toBe(false);
    expect(upSwapOnUpBody.data?.status).toBeUndefined();
    expect(upSwapOnUpBody.error?.code).toBe("E_USAGE");
    expect(upSwapOnUpBody.error?.message).toContain("different Docker daemon");
    expect(await Bun.file(swapOnUp.engineStateBFile).exists()).toBe(true);
    expect(await Bun.file(swapOnUp.engineStateFile).exists()).toBe(false);

    // On daemon B, `down` / `down --recover` refuse and preserve B's stack.
    const downSwapB = await swapOnUp.runCli(["down", "--recover", "--json"]);
    expect(downSwapB.exit).toBe(1);
    expect((JSON.parse(downSwapB.stdout) as { ok?: boolean }).ok).toBe(false);
    expect(await Bun.file(swapOnUp.engineStateBFile).exists()).toBe(true);

    // Switching the same endpoint back to daemon A while daemon B still runs
    // the stack must NOT let `down` / `down --recover` retire the generation
    // or let `status --json` switch to default-native.
    await rm(swapOnUp.wrongDaemonFile, { force: true });
    const downSwapA = await swapOnUp.runCli(["down", "--recover", "--json"]);
    expect(downSwapA.exit).toBe(1);
    const downSwapABody = JSON.parse(downSwapA.stdout) as {
      ok?: boolean;
      data?: { status?: string };
      error?: { code?: string; message?: string };
    };
    expect(downSwapABody.ok).toBe(false);
    expect(downSwapABody.data?.status).toBeUndefined();
    expect(downSwapABody.error?.code).toBe("E_USAGE");
    expect(await Bun.file(swapOnUp.engineStateBFile).exists()).toBe(true);

    const statusSwapA = await swapOnUp.runCli(["status", "--json"]);
    expect(statusSwapA.exit).toBe(0);
    const statusSwapABody = JSON.parse(statusSwapA.stdout) as {
      engine?: string;
      engine_source?: string;
      engine_reason?: string;
      runtime_ok?: boolean;
    };
    expect(statusSwapABody.engine).toBe("compose");
    expect(statusSwapABody.engine_source).toBe("default-compose");
    expect(statusSwapABody.engine_reason).toBe("compose_launch_unverified");
    expect(statusSwapABody.runtime_ok).toBe(false);
  },
  120_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native authored Compose preserves protection on readiness throw and allows post-probe-timeout recovery without trusting empty listings",
  async () => {
    // 9a. Switching daemon A -> B at `compose up` while B's readiness inspect
    //     throws must still reconcile launch identity and mark the launch
    //     unverified so switching back to daemon A cannot retire the
    //     generation via `down --recover` or switch `status` to default-native.
    const readinessThrow = await createAuthoredFixture(true);
    await Bun.write(readinessThrow.swapOnComposeUpFile, "1\n");
    await Bun.write(readinessThrow.failReadinessInspectFile, "1\n");
    const upReadinessThrow = await readinessThrow.runCli([
      "up",
      "-d",
      "--json",
    ]);
    expect(upReadinessThrow.exit).toBe(1);
    const upReadinessThrowBody = JSON.parse(upReadinessThrow.stdout) as {
      ok?: boolean;
      data?: { status?: string };
    };
    expect(upReadinessThrowBody.ok).toBe(false);
    expect(upReadinessThrowBody.data?.status).toBeUndefined();
    expect(await Bun.file(readinessThrow.engineStateBFile).exists()).toBe(true);
    expect(await Bun.file(readinessThrow.engineStateFile).exists()).toBe(false);

    // Switch back to daemon A and restore readiness queries: `down --recover`
    // must still refuse and `status --json` must stay protected on Compose.
    await rm(readinessThrow.wrongDaemonFile, { force: true });
    await rm(readinessThrow.failReadinessInspectFile, { force: true });
    const downReadinessA = await readinessThrow.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downReadinessA.exit).toBe(1);
    const downReadinessABody = JSON.parse(downReadinessA.stdout) as {
      ok?: boolean;
      data?: { status?: string };
      error?: { code?: string; message?: string };
    };
    expect(downReadinessABody.ok).toBe(false);
    expect(downReadinessABody.data?.status).toBeUndefined();
    expect(downReadinessABody.error?.code).toBe("E_USAGE");
    expect(await Bun.file(readinessThrow.engineStateBFile).exists()).toBe(true);

    const statusReadinessA = await readinessThrow.runCli(["status", "--json"]);
    expect(statusReadinessA.exit).toBe(0);
    const statusReadinessABody = JSON.parse(statusReadinessA.stdout) as {
      engine?: string;
      engine_source?: string;
      engine_reason?: string;
      runtime_ok?: boolean;
    };
    expect(statusReadinessABody.engine).toBe("compose");
    expect(statusReadinessABody.engine_source).toBe("default-compose");
    expect(statusReadinessABody.engine_reason).toBe(
      "compose_launch_unverified"
    );
    expect(statusReadinessABody.runtime_ok).toBe(false);

    // 9b. Keeping daemon A throughout and timing out both final identity
    //     probes after `compose up` succeeds must preserve daemon A's saved
    //     identity (marking `dockerDaemonPostEffectUnconfirmed` rather than
    //     `unverified`), so once probes recover, `down --recover` (including
    //     with explicit `HACK_RUNTIME_BACKEND=compose`) verifies daemon A,
    //     confirms live owned resources, stops A's stack, and allows
    //     subsequent `status --json` to return to default-native.
    const postUpTimeout = await createAuthoredFixture(true);
    await Bun.write(postUpTimeout.failInfoAfterComposeUpFile, "1\n");
    const upPostTimeout = await postUpTimeout.runCli(["up", "-d", "--json"]);
    expect(upPostTimeout.exit).toBe(1);
    const upPostTimeoutBody = JSON.parse(upPostTimeout.stdout) as {
      ok?: boolean;
      data?: { status?: string };
      error?: { code?: string; message?: string };
    };
    expect(upPostTimeoutBody.ok).toBe(false);
    expect(upPostTimeoutBody.data?.status).toBeUndefined();
    expect(upPostTimeoutBody.error?.code).toBe("E_USAGE");
    expect(upPostTimeoutBody.error?.message).toContain(
      "Could not verify the Docker daemon after two attempts"
    );
    expect(await Bun.file(postUpTimeout.engineStateFile).exists()).toBe(true);

    const postTimeoutState = JSON.parse(
      await readFile(
        join(postUpTimeout.hackDir, ".internal", "runtime-state.json"),
        "utf8"
      )
    ) as {
      entries?: Array<{
        dockerDaemonIdentity?: string;
        dockerDaemonIdentityState?: string;
        dockerDaemonPostEffectUnconfirmed?: boolean;
      }>;
    };
    expect(postTimeoutState.entries?.[0]?.dockerDaemonIdentity).toMatch(
      /^[a-f0-9]{64}$/
    );
    expect(
      postTimeoutState.entries?.[0]?.dockerDaemonIdentityState
    ).toBeUndefined();
    expect(
      postTimeoutState.entries?.[0]?.dockerDaemonPostEffectUnconfirmed
    ).toBe(true);

    // While probes are still failing, `down --recover` refuses.
    const downStillTimingOut = await postUpTimeout.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downStillTimingOut.exit).toBe(1);
    expect(await Bun.file(postUpTimeout.engineStateFile).exists()).toBe(true);

    // Once probes recover on daemon A, explicit Compose `down --recover`
    // verifies ownership on daemon A and cleanly stops the running stack.
    await rm(postUpTimeout.failInfoFile, { force: true });
    const downRecovered = await postUpTimeout.runCli(
      ["down", "--recover", "--json"],
      { HACK_RUNTIME_BACKEND: "compose" }
    );
    expect({
      exit: downRecovered.exit,
      stdout: downRecovered.stdout,
      stderr: downRecovered.stderr,
    }).toMatchObject({ exit: 0 });
    expect(
      (
        JSON.parse(downRecovered.stdout) as {
          ok?: boolean;
          data?: { status?: string };
        }
      ).data?.status
    ).toBe("stopped");
    expect(await Bun.file(postUpTimeout.engineStateFile).exists()).toBe(false);

    const statusRecovered = await postUpTimeout.runCli(["status", "--json"]);
    expect(statusRecovered.exit).toBe(0);
    const statusRecoveredBody = JSON.parse(statusRecovered.stdout) as {
      data?: { engine?: string; engine_source?: string };
      engine?: string;
      engine_source?: string;
    };
    expect(statusRecoveredBody.data?.engine ?? statusRecoveredBody.engine).toBe(
      "native"
    );
    expect(
      statusRecoveredBody.data?.engine_source ??
        statusRecoveredBody.engine_source
    ).toBe("default-native");

    // 9c. If post-startup verification timed out (`dockerDaemonPostEffectUnconfirmed`)
    //     and daemon A has NO owned containers/networks once probes recover,
    //     `down --recover` must refuse rather than trusting an empty listing
    //     to retire the generation and switch `status` to default-native.
    const postUpTimeoutEmpty = await createAuthoredFixture(true);
    await Bun.write(postUpTimeoutEmpty.failInfoAfterComposeUpFile, "1\n");
    const upPostTimeoutEmpty = await postUpTimeoutEmpty.runCli([
      "up",
      "-d",
      "--json",
    ]);
    expect(upPostTimeoutEmpty.exit).toBe(1);
    await rm(postUpTimeoutEmpty.failInfoFile, { force: true });
    await rm(postUpTimeoutEmpty.engineStateFile, { force: true });

    const callsBeforeEmptyRecover = await readFile(
      postUpTimeoutEmpty.callsFile,
      "utf8"
    );
    const downEmptyRecover = await postUpTimeoutEmpty.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downEmptyRecover.exit).toBe(1);
    const downEmptyRecoverBody = JSON.parse(downEmptyRecover.stdout) as {
      ok?: boolean;
      data?: { status?: string };
      error?: { code?: string; message?: string };
    };
    expect(downEmptyRecoverBody.ok).toBe(false);
    expect(downEmptyRecoverBody.data?.status).toBeUndefined();
    expect(downEmptyRecoverBody.error?.code).toBe("E_USAGE");
    expect(downEmptyRecoverBody.error?.message).toContain(
      "post-startup daemon verification was incomplete"
    );
    expect(
      (await readFile(postUpTimeoutEmpty.callsFile, "utf8")).slice(
        callsBeforeEmptyRecover.length
      )
    ).not.toContain("down --remove-orphans");

    const statusEmptyStillProtected = await postUpTimeoutEmpty.runCli([
      "status",
      "--json",
    ]);
    expect(statusEmptyStillProtected.exit).toBe(0);
    const statusEmptyBody = JSON.parse(statusEmptyStillProtected.stdout) as {
      engine?: string;
      engine_source?: string;
      engine_reason?: string;
      runtime_ok?: boolean;
    };
    expect(statusEmptyBody.engine).toBe("compose");
    expect(statusEmptyBody.engine_source).toBe("default-compose");
    expect(statusEmptyBody.engine_reason).toBe("compose_launch_unverified");
    expect(statusEmptyBody.runtime_ok).toBe(false);
  },
  120_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native authored Compose recovery requires pending-generation evidence and preserves uncertainty when endpoint reverts before catch",
  async () => {
    // 10a. Start generation 1 on daemon A, switch to daemon B during `restart`
    //      with post-start identity probe timeout, then switch back to A and
    //      restore probes. Daemon A still holds generation 1, but `down --recover`
    //      must NOT accept generation 1 as proof of generation 2's pending
    //      launch; it must refuse without stopping A or retiring generation 2
    //      while daemon B keeps running generation 2.
    const restartSwap = await createAuthoredFixture(true);
    const upGen1 = await restartSwap.runCli(["up", "-d", "--json"]);
    expect({
      exit: upGen1.exit,
      stdout: upGen1.stdout,
      stderr: upGen1.stderr,
    }).toMatchObject({ exit: 0 });
    expect(await Bun.file(restartSwap.engineStateFile).exists()).toBe(true);
    const gen1Doc = (await Bun.file(restartSwap.engineStateFile).json()) as {
      services: { web: { labels: Record<string, string> } };
    };
    const gen1Id =
      gen1Doc.services.web.labels["io.hack.native-config.generation"];
    expect(gen1Id).toMatch(/^[a-f0-9]{32}$/);

    await Bun.write(restartSwap.swapOnComposeUpFile, "1\n");
    await Bun.write(restartSwap.failInfoAfterComposeUpFile, "1\n");
    const restartRes = await restartSwap.runCli(["restart", "--json"]);
    expect(restartRes.exit).toBe(1);
    expect(await Bun.file(restartSwap.engineStateFile).exists()).toBe(true);
    expect(await Bun.file(restartSwap.engineStateBFile).exists()).toBe(true);
    const gen2Doc = (await Bun.file(restartSwap.engineStateBFile).json()) as {
      services: { web: { labels: Record<string, string> } };
    };
    const gen2Id =
      gen2Doc.services.web.labels["io.hack.native-config.generation"];
    expect(gen2Id).toMatch(/^[a-f0-9]{32}$/);
    expect(gen2Id).not.toBe(gen1Id);

    // Switch back to daemon A and restore identity probes.
    await rm(restartSwap.wrongDaemonFile, { force: true });
    await rm(restartSwap.failInfoFile, { force: true });
    const callsBeforeRestartRecover = await readFile(
      restartSwap.callsFile,
      "utf8"
    );
    const downRestartA = await restartSwap.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downRestartA.exit).toBe(1);
    const downRestartABody = JSON.parse(downRestartA.stdout) as {
      ok?: boolean;
      data?: { status?: string };
      error?: { code?: string; message?: string };
    };
    expect(downRestartABody.ok).toBe(false);
    expect(downRestartABody.data?.status).toBeUndefined();
    expect(downRestartABody.error?.code).toBe("E_USAGE");
    expect(downRestartABody.error?.message).toContain(
      "no owned containers for the pending generation were found here"
    );
    expect(
      (await readFile(restartSwap.callsFile, "utf8")).slice(
        callsBeforeRestartRecover.length
      )
    ).not.toContain("down --remove-orphans");
    expect(await Bun.file(restartSwap.engineStateFile).exists()).toBe(true);
    expect(await Bun.file(restartSwap.engineStateBFile).exists()).toBe(true);

    // Positive control: `restart` stays on daemon A with post-start identity
    // probe timeout -> once probes recover, daemon A holds generation 2 and
    // `down --recover` verifies it, stops cleanly, and returns status to native.
    const restartSameDaemon = await createAuthoredFixture(true);
    const upSameGen1 = await restartSameDaemon.runCli(["up", "-d", "--json"]);
    expect(upSameGen1.exit).toBe(0);
    await Bun.write(restartSameDaemon.failInfoAfterComposeUpFile, "1\n");
    const restartSame = await restartSameDaemon.runCli(["restart", "--json"]);
    expect(restartSame.exit).toBe(1);
    await rm(restartSameDaemon.failInfoFile, { force: true });
    const downSameRecover = await restartSameDaemon.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect({
      exit: downSameRecover.exit,
      stdout: downSameRecover.stdout,
      stderr: downSameRecover.stderr,
    }).toMatchObject({ exit: 0 });
    expect(
      (
        JSON.parse(downSameRecover.stdout) as {
          ok?: boolean;
          data?: { status?: string };
        }
      ).data?.status
    ).toBe("stopped");
    expect(await Bun.file(restartSameDaemon.engineStateFile).exists()).toBe(
      false
    );

    // 10b. Dispatch `compose up` to daemon B, fail B's readiness inspect, and
    //      revert the endpoint back to daemon A BEFORE the catch handler probes
    //      `docker info`. Even though A answers during catch, post-dispatch
    //      uncertainty must be preserved so `down --recover` on empty daemon A
    //      refuses and `status --json` stays protected on Compose while B runs.
    const revertBeforeCatch = await createAuthoredFixture(true);
    await Bun.write(revertBeforeCatch.swapOnComposeUpFile, "1\n");
    await Bun.write(revertBeforeCatch.failReadinessInspectFile, "1\n");
    await Bun.write(
      revertBeforeCatch.revertToDaemonAOnReadinessFailFile,
      "1\n"
    );
    const upRevert = await revertBeforeCatch.runCli(["up", "-d", "--json"]);
    expect(upRevert.exit).toBe(1);
    expect((JSON.parse(upRevert.stdout) as { ok?: boolean }).ok).toBe(false);
    expect(await Bun.file(revertBeforeCatch.engineStateBFile).exists()).toBe(
      true
    );
    expect(await Bun.file(revertBeforeCatch.engineStateFile).exists()).toBe(
      false
    );
    // Endpoint already reverted to daemon A before catch ran.
    expect(await Bun.file(revertBeforeCatch.wrongDaemonFile).exists()).toBe(
      false
    );
    await rm(revertBeforeCatch.failReadinessInspectFile, { force: true });

    const callsBeforeRevertRecover = await readFile(
      revertBeforeCatch.callsFile,
      "utf8"
    );
    const downRevertA = await revertBeforeCatch.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downRevertA.exit).toBe(1);
    const downRevertABody = JSON.parse(downRevertA.stdout) as {
      ok?: boolean;
      data?: { status?: string };
      error?: { code?: string; message?: string };
    };
    expect(downRevertABody.ok).toBe(false);
    expect(downRevertABody.data?.status).toBeUndefined();
    expect(downRevertABody.error?.code).toBe("E_USAGE");
    expect(downRevertABody.error?.message).toContain(
      "no owned containers for the pending generation were found here"
    );
    expect(
      (await readFile(revertBeforeCatch.callsFile, "utf8")).slice(
        callsBeforeRevertRecover.length
      )
    ).not.toContain("down --remove-orphans");
    expect(await Bun.file(revertBeforeCatch.engineStateBFile).exists()).toBe(
      true
    );

    const statusRevertA = await revertBeforeCatch.runCli(["status", "--json"]);
    expect(statusRevertA.exit).toBe(0);
    const statusRevertABody = JSON.parse(statusRevertA.stdout) as {
      engine?: string;
      engine_source?: string;
      engine_reason?: string;
      runtime_ok?: boolean;
    };
    expect(statusRevertABody.engine).toBe("compose");
    expect(statusRevertABody.engine_source).toBe("default-compose");
    expect(statusRevertABody.engine_reason).toBe("compose_launch_unverified");
    expect(statusRevertABody.runtime_ok).toBe(false);
  },
  120_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native consecutive unchanged up -d ties verification and recovery to each Compose dispatch",
  async () => {
    // 11a. Two consecutive unchanged `up -d` calls: Run 1 starts on daemon A;
    //      Run 2 swaps to daemon B at `compose up` and reverts to A before
    //      readiness. Run 2 mints a fresh generation so A's prior containers
    //      cannot satisfy readiness, `up` never reports `ready`, `down` /
    //      `down --recover` on A refuse, and `status` stays on Compose while B
    //      keeps running.
    const unchangedRevertBeforeReady = await createAuthoredFixture(true);
    const up1a = await unchangedRevertBeforeReady.runCli([
      "up",
      "-d",
      "--json",
    ]);
    expect(up1a.exit).toBe(0);
    const gen1aDoc = (await Bun.file(
      unchangedRevertBeforeReady.engineStateFile
    ).json()) as {
      services: { web: { labels: Record<string, string> } };
    };
    const gen1aId =
      gen1aDoc.services.web.labels["io.hack.native-config.generation"];

    await Bun.write(unchangedRevertBeforeReady.swapOnComposeUpFile, "1\n");
    await Bun.write(
      unchangedRevertBeforeReady.revertToDaemonAAfterComposeUpFile,
      "1\n"
    );
    const up2a = await unchangedRevertBeforeReady.runCli(
      ["up", "-d", "--json"],
      { HACK_COMPOSE_STARTUP_TIMEOUT_MS: "1500" }
    );
    expect(up2a.exit).toBe(1);
    const up2aBody = JSON.parse(up2a.stdout) as {
      ok?: boolean;
      data?: { status?: string };
    };
    expect(up2aBody.ok).toBe(false);
    expect(up2aBody.data?.status).toBeUndefined();
    expect(
      await Bun.file(unchangedRevertBeforeReady.engineStateBFile).exists()
    ).toBe(true);
    const gen2aDoc = (await Bun.file(
      unchangedRevertBeforeReady.engineStateBFile
    ).json()) as {
      services: { web: { labels: Record<string, string> } };
    };
    const gen2aId =
      gen2aDoc.services.web.labels["io.hack.native-config.generation"];
    expect(gen2aId).toMatch(/^[a-f0-9]{32}$/);
    expect(gen2aId).not.toBe(gen1aId);

    const callsBeforeDownA = await readFile(
      unchangedRevertBeforeReady.callsFile,
      "utf8"
    );
    const downPlainA = await unchangedRevertBeforeReady.runCli([
      "down",
      "--json",
    ]);
    expect(downPlainA.exit).toBe(1);
    const downRecoverA = await unchangedRevertBeforeReady.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downRecoverA.exit).toBe(1);
    expect(
      (await readFile(unchangedRevertBeforeReady.callsFile, "utf8")).slice(
        callsBeforeDownA.length
      )
    ).not.toContain("down --remove-orphans");
    expect(
      await Bun.file(unchangedRevertBeforeReady.engineStateBFile).exists()
    ).toBe(true);
    const status11a = await unchangedRevertBeforeReady.runCli([
      "status",
      "--json",
    ]);
    expect(status11a.exit).toBe(0);
    const status11aBody = JSON.parse(status11a.stdout) as {
      engine?: string;
      engine_source?: string;
    };
    expect(status11aBody.engine).toBe("compose");
    expect(status11aBody.engine_source).toBe("default-compose");

    // 11b. Two consecutive unchanged `up -d` calls: Run 2 swaps to B at
    //      `compose up`, passes readiness on B, and reverts to A right before
    //      finalization. Finalization rejects because A lacks generation 2,
    //      `down --recover` on A refuses, and `status` stays on Compose.
    const unchangedRevertBeforeFinal = await createAuthoredFixture(true);
    expect(
      (await unchangedRevertBeforeFinal.runCli(["up", "-d", "--json"])).exit
    ).toBe(0);
    await Bun.write(unchangedRevertBeforeFinal.swapOnComposeUpFile, "1\n");
    await Bun.write(
      unchangedRevertBeforeFinal.revertToDaemonAAfterReadinessFile,
      "2\n"
    );
    const up2b = await unchangedRevertBeforeFinal.runCli(
      ["up", "-d", "--json"],
      { HACK_COMPOSE_STARTUP_TIMEOUT_MS: "5000" }
    );
    expect(up2b.exit).toBe(1);
    const up2bBody = JSON.parse(up2b.stdout) as {
      ok?: boolean;
      data?: { status?: string };
      error?: { code?: string; message?: string };
    };
    expect(up2bBody.ok).toBe(false);
    expect(up2bBody.data?.status).toBeUndefined();
    expect(up2bBody.error?.code).toBe("E_USAGE");
    expect(up2bBody.error?.message).toContain(
      "did not report owned containers for this Compose generation"
    );
    expect(
      await Bun.file(unchangedRevertBeforeFinal.engineStateBFile).exists()
    ).toBe(true);
    const downRecover11b = await unchangedRevertBeforeFinal.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downRecover11b.exit).toBe(1);
    const status11b = await unchangedRevertBeforeFinal.runCli([
      "status",
      "--json",
    ]);
    expect(status11b.exit).toBe(0);
    const status11bBody = JSON.parse(status11b.stdout) as {
      engine?: string;
      engine_source?: string;
    };
    expect(status11bBody.engine).toBe("compose");
    expect(status11bBody.engine_source).toBe("default-compose");

    // 11c. Two consecutive unchanged `up -d` calls: Run 2 swaps to B at
    //      `compose up` and final identity probes time out. After reverting to
    //      A and restoring probes, `down --recover` on A must refuse rather
    //      than accepting A's Run-1 containers as proof of Run 2.
    const unchangedTimeoutSwap = await createAuthoredFixture(true);
    expect(
      (await unchangedTimeoutSwap.runCli(["up", "-d", "--json"])).exit
    ).toBe(0);
    await Bun.write(unchangedTimeoutSwap.swapOnComposeUpFile, "1\n");
    await Bun.write(unchangedTimeoutSwap.failInfoAfterComposeUpFile, "1\n");
    const up2c = await unchangedTimeoutSwap.runCli(["up", "-d", "--json"]);
    expect(up2c.exit).toBe(1);
    expect(await Bun.file(unchangedTimeoutSwap.engineStateBFile).exists()).toBe(
      true
    );
    await rm(unchangedTimeoutSwap.wrongDaemonFile, { force: true });
    await rm(unchangedTimeoutSwap.failInfoFile, { force: true });
    const callsBefore11cRecover = await readFile(
      unchangedTimeoutSwap.callsFile,
      "utf8"
    );
    const downRecover11c = await unchangedTimeoutSwap.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downRecover11c.exit).toBe(1);
    const downRecover11cBody = JSON.parse(downRecover11c.stdout) as {
      ok?: boolean;
      error?: { code?: string; message?: string };
    };
    expect(downRecover11cBody.ok).toBe(false);
    expect(downRecover11cBody.error?.code).toBe("E_USAGE");
    expect(downRecover11cBody.error?.message).toContain(
      "no owned containers for the pending generation were found here"
    );
    expect(
      (await readFile(unchangedTimeoutSwap.callsFile, "utf8")).slice(
        callsBefore11cRecover.length
      )
    ).not.toContain("down --remove-orphans");
    expect(await Bun.file(unchangedTimeoutSwap.engineStateBFile).exists()).toBe(
      true
    );
    const status11c = await unchangedTimeoutSwap.runCli(["status", "--json"]);
    expect(status11c.exit).toBe(0);
    const status11cBody = JSON.parse(status11c.stdout) as {
      engine?: string;
      engine_source?: string;
    };
    expect(status11cBody.engine).toBe("compose");
    expect(status11cBody.engine_source).toBe("default-compose");

    // 11d. Temporary `HACK_RUNTIME_BACKEND=compose` pin on Apple Silicon with
    //      bundled native installed also mints a fresh generation per `up` so
    //      stale daemon-A containers cannot validate a swapped daemon-B launch
    //      that reverts to A before readiness, and subsequent unpinned `down`
    //      / `status` never switch to native while B keeps running.
    const pinnedComposeSwap = await createAuthoredFixture(true);
    const up1d = await pinnedComposeSwap.runCli(["up", "-d", "--json"], {
      HACK_RUNTIME_BACKEND: "compose",
    });
    expect(up1d.exit).toBe(0);
    const gen1dDoc = (await Bun.file(
      pinnedComposeSwap.engineStateFile
    ).json()) as {
      services: { web: { labels: Record<string, string> } };
    };
    const gen1dId =
      gen1dDoc.services.web.labels["io.hack.native-config.generation"];
    await Bun.write(pinnedComposeSwap.swapOnComposeUpFile, "1\n");
    await Bun.write(pinnedComposeSwap.revertToDaemonAAfterComposeUpFile, "1\n");
    const up2d = await pinnedComposeSwap.runCli(["up", "-d", "--json"], {
      HACK_RUNTIME_BACKEND: "compose",
      HACK_COMPOSE_STARTUP_TIMEOUT_MS: "1500",
    });
    expect(up2d.exit).toBe(1);
    const up2dBody = JSON.parse(up2d.stdout) as {
      ok?: boolean;
      data?: { status?: string };
    };
    expect(up2dBody.ok).toBe(false);
    expect(up2dBody.data?.status).toBeUndefined();
    expect(await Bun.file(pinnedComposeSwap.engineStateBFile).exists()).toBe(
      true
    );
    const gen2dDoc = (await Bun.file(
      pinnedComposeSwap.engineStateBFile
    ).json()) as {
      services: { web: { labels: Record<string, string> } };
    };
    const gen2dId =
      gen2dDoc.services.web.labels["io.hack.native-config.generation"];
    expect(gen2dId).toMatch(/^[a-f0-9]{32}$/);
    expect(gen2dId).not.toBe(gen1dId);
    const callsBefore11dDown = await readFile(
      pinnedComposeSwap.callsFile,
      "utf8"
    );
    const downPlain11d = await pinnedComposeSwap.runCli(["down", "--json"]);
    expect(downPlain11d.exit).toBe(1);
    const downRecover11d = await pinnedComposeSwap.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downRecover11d.exit).toBe(1);
    expect(
      (await readFile(pinnedComposeSwap.callsFile, "utf8")).slice(
        callsBefore11dDown.length
      )
    ).not.toContain("down --remove-orphans");
    expect(await Bun.file(pinnedComposeSwap.engineStateBFile).exists()).toBe(
      true
    );
    const status11d = await pinnedComposeSwap.runCli(["status", "--json"]);
    expect(status11d.exit).toBe(0);
    const status11dBody = JSON.parse(status11d.stdout) as {
      engine?: string;
      engine_source?: string;
    };
    expect(status11dBody.engine).toBe("compose");
    expect(status11dBody.engine_source).toBe("default-compose");

    // 11d-positive. Same-daemon temporary `HACK_RUNTIME_BACKEND=compose` pin
    //               succeeds on consecutive `up -d` calls, retires cleanly
    //               under unpinned `down`, and returns `status` to native.
    const pinnedComposeSame = await createAuthoredFixture(true);
    expect(
      (
        await pinnedComposeSame.runCli(["up", "-d", "--json"], {
          HACK_RUNTIME_BACKEND: "compose",
        })
      ).exit
    ).toBe(0);
    const upPinnedSame2 = await pinnedComposeSame.runCli(
      ["up", "-d", "--json"],
      { HACK_RUNTIME_BACKEND: "compose" }
    );
    expect(upPinnedSame2.exit).toBe(0);
    expect(
      (
        JSON.parse(upPinnedSame2.stdout) as {
          ok?: boolean;
          data?: { status?: string };
        }
      ).data?.status
    ).toBe("ready");
    const downPinnedSame = await pinnedComposeSame.runCli(["down", "--json"]);
    expect(downPinnedSame.exit).toBe(0);
    expect(
      (
        JSON.parse(downPinnedSame.stdout) as {
          ok?: boolean;
          data?: { status?: string };
        }
      ).data?.status
    ).toBe("stopped");
    const statusPinnedAfterDown = await pinnedComposeSame.runCli([
      "status",
      "--json",
    ]);
    const statusPinnedAfterDownBody = JSON.parse(
      statusPinnedAfterDown.stdout
    ) as {
      data?: { engine?: string; engine_source?: string };
      engine?: string;
      engine_source?: string;
    };
    expect(
      statusPinnedAfterDownBody.data?.engine ?? statusPinnedAfterDownBody.engine
    ).toBe("native");
    expect(
      statusPinnedAfterDownBody.data?.engine_source ??
        statusPinnedAfterDownBody.engine_source
    ).toBe("default-native");

    // 11e. Ordinary Compose default (`bundled_native_missing` — no bundled
    //      native runtime) preserves unchanged-`up` generation reuse and does
    //      not set `launchDefaultCompose`, while still blocking `down --recover`
    //      if a reused-generation dispatch ends with unconfirmed daemon probes.
    const noNativeBundle = await createAuthoredFixture(true);
    const missingAssetsEnv = {
      HACK_ASSETS_DIR: join(noNativeBundle.root, "missing-assets"),
    };
    expect(
      (await noNativeBundle.runCli(["up", "-d", "--json"], missingAssetsEnv))
        .exit
    ).toBe(0);
    const noBundleGen1Doc = (await Bun.file(
      noNativeBundle.engineStateFile
    ).json()) as {
      services: { web: { labels: Record<string, string> } };
    };
    const noBundleGen1Id =
      noBundleGen1Doc.services.web.labels["io.hack.native-config.generation"];
    const noBundleUp2 = await noNativeBundle.runCli(
      ["up", "-d", "--json"],
      missingAssetsEnv
    );
    expect(noBundleUp2.exit).toBe(0);
    const noBundleGen2Doc = (await Bun.file(
      noNativeBundle.engineStateFile
    ).json()) as {
      services: { web: { labels: Record<string, string> } };
    };
    expect(
      noBundleGen2Doc.services.web.labels["io.hack.native-config.generation"]
    ).toBe(noBundleGen1Id);
    const noBundleRuntimeState = await readFile(
      join(noNativeBundle.hackDir, ".internal", "runtime-state.json"),
      "utf8"
    );
    expect(noBundleRuntimeState).not.toContain("launchDefaultCompose");

    // A reused-generation launch whose post-start identity probes time out
    // still refuses `down --recover` rather than accepting stale containers.
    await Bun.write(noNativeBundle.swapOnComposeUpFile, "1\n");
    await Bun.write(noNativeBundle.failInfoAfterComposeUpFile, "1\n");
    const noBundleUp3 = await noNativeBundle.runCli(
      ["up", "-d", "--json"],
      missingAssetsEnv
    );
    expect(noBundleUp3.exit).toBe(1);
    await rm(noNativeBundle.wrongDaemonFile, { force: true });
    await rm(noNativeBundle.failInfoFile, { force: true });
    const noBundleRecover = await noNativeBundle.runCli(
      ["down", "--recover", "--json"],
      missingAssetsEnv
    );
    expect(noBundleRecover.exit).toBe(1);
    const noBundleRecoverBody = JSON.parse(noBundleRecover.stdout) as {
      ok?: boolean;
      error?: { code?: string; message?: string };
    };
    expect(noBundleRecoverBody.ok).toBe(false);
    expect(noBundleRecoverBody.error?.code).toBe("E_USAGE");
    expect(noBundleRecoverBody.error?.message).toContain(
      "reused an existing generation ID"
    );

    // 11f. Positive controls on the same daemon A: two consecutive unchanged
    //      `up -d` calls succeed and retire cleanly, and a post-start probe
    //      timeout on the second unchanged `up -d` recovers cleanly on A.
    const sameDaemonWarm = await createAuthoredFixture(true);
    expect((await sameDaemonWarm.runCli(["up", "-d", "--json"])).exit).toBe(0);
    const upWarm2 = await sameDaemonWarm.runCli(["up", "-d", "--json"]);
    expect(upWarm2.exit).toBe(0);
    expect(
      (
        JSON.parse(upWarm2.stdout) as {
          ok?: boolean;
          data?: { status?: string };
        }
      ).data?.status
    ).toBe("ready");
    const downWarm = await sameDaemonWarm.runCli(["down", "--json"]);
    expect(downWarm.exit).toBe(0);
    expect(
      (
        JSON.parse(downWarm.stdout) as {
          ok?: boolean;
          data?: { status?: string };
        }
      ).data?.status
    ).toBe("stopped");
    const statusWarmAfterDown = await sameDaemonWarm.runCli([
      "status",
      "--json",
    ]);
    const statusWarmBody = JSON.parse(statusWarmAfterDown.stdout) as {
      data?: { engine?: string; engine_source?: string };
      engine?: string;
      engine_source?: string;
    };
    expect(statusWarmBody.data?.engine ?? statusWarmBody.engine).toBe("native");
    expect(
      statusWarmBody.data?.engine_source ?? statusWarmBody.engine_source
    ).toBe("default-native");

    const sameDaemonWarmTimeout = await createAuthoredFixture(true);
    expect(
      (await sameDaemonWarmTimeout.runCli(["up", "-d", "--json"])).exit
    ).toBe(0);
    await Bun.write(sameDaemonWarmTimeout.failInfoAfterComposeUpFile, "1\n");
    const upWarmTimeout = await sameDaemonWarmTimeout.runCli([
      "up",
      "-d",
      "--json",
    ]);
    expect(upWarmTimeout.exit).toBe(1);
    await rm(sameDaemonWarmTimeout.failInfoFile, { force: true });
    const downWarmRecover = await sameDaemonWarmTimeout.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downWarmRecover.exit).toBe(0);
    expect(
      (
        JSON.parse(downWarmRecover.stdout) as {
          ok?: boolean;
          data?: { status?: string };
        }
      ).data?.status
    ).toBe("stopped");
    const statusWarmRecover = await sameDaemonWarmTimeout.runCli([
      "status",
      "--json",
    ]);
    const statusWarmRecoverBody = JSON.parse(statusWarmRecover.stdout) as {
      data?: { engine?: string; engine_source?: string };
      engine?: string;
      engine_source?: string;
    };
    expect(
      statusWarmRecoverBody.data?.engine ?? statusWarmRecoverBody.engine
    ).toBe("native");
    expect(
      statusWarmRecoverBody.data?.engine_source ??
        statusWarmRecoverBody.engine_source
    ).toBe("default-native");

    // 11g. Unpinned fresh `up -d`: swaps to daemon B at `compose up`, passes
    //      readiness on B, and would revert to A during finalization's
    //      ownership probe (`network ls` #3). Because finalization verifies
    //      daemon identity sequentially BEFORE taking the final ownership
    //      snapshot (and again after), it refuses immediately on daemon B
    //      rather than pairing B's fresh generation with A's daemon ID.
    const revertDuringFinal = await createAuthoredFixture(true);
    await Bun.write(revertDuringFinal.swapOnComposeUpFile, "1\n");
    await Bun.write(revertDuringFinal.revertToDaemonAAfterReadinessFile, "3\n");
    const upRevertDuringFinal = await revertDuringFinal.runCli(
      ["up", "-d", "--json"],
      { HACK_COMPOSE_STARTUP_TIMEOUT_MS: "5000" }
    );
    expect(upRevertDuringFinal.exit).toBe(1);
    const upRevertDuringFinalBody = JSON.parse(upRevertDuringFinal.stdout) as {
      ok?: boolean;
      data?: { status?: string };
      error?: { code?: string; message?: string };
    };
    expect(upRevertDuringFinalBody.ok).toBe(false);
    expect(upRevertDuringFinalBody.data?.status).toBeUndefined();
    expect(upRevertDuringFinalBody.error?.code).toBe("E_USAGE");
    expect(upRevertDuringFinalBody.error?.message).toContain(
      "different Docker daemon"
    );
    expect(await Bun.file(revertDuringFinal.engineStateBFile).exists()).toBe(
      true
    );
    // Revert to A and confirm A cannot retire B's stack or switch to native.
    await rm(revertDuringFinal.wrongDaemonFile, { force: true });
    const down11g = await revertDuringFinal.runCli(["down", "--json"]);
    expect(down11g.exit).toBe(1);
    const downRecover11g = await revertDuringFinal.runCli([
      "down",
      "--recover",
      "--json",
    ]);
    expect(downRecover11g.exit).toBe(1);
    const status11g = await revertDuringFinal.runCli(["status", "--json"]);
    expect(status11g.exit).toBe(0);
    const status11gBody = JSON.parse(status11g.stdout) as {
      engine?: string;
      engine_source?: string;
    };
    expect(status11gBody.engine).toBe("compose");
    expect(status11gBody.engine_source).toBe("default-compose");
  },
  120_000
);

test.skipIf(!isAppleSilicon)(
  "CLI default-native does not trust an empty listing from a different Docker daemon when saved launch identity exists",
  async () => {
    const f = await createDefaultNativeCliFixture({
      composeYaml: "name: demo\nservices:\n  web:\n    image: example/web:1\n",
      dockerScript: `#!/bin/sh
DAEMON_ID=$(cat "__DAEMON_ID_FILE__" 2>/dev/null || true)
echo "DOCKER_HOST=$DOCKER_HOST :: DAEMON_ID=$DAEMON_ID :: $*" >> "__CALLS__"
if [ "$1" = "ps" ]; then
  exit 0
fi
if [ "$1" = "info" ]; then
  if [ "$2" = "--format" ] && [ "$3" = "{{.ID}}" ]; then
    echo "$DAEMON_ID"
    exit 0
  fi
  echo "Docker Engine"
  exit 0
fi
exit 0
`,
    });
    const daemonIdFile = join(f.root, "daemon-id.txt");
    const fakeDockerPath = join(f.root, "bin", "docker");
    await Bun.write(
      fakeDockerPath,
      (await readFile(fakeDockerPath, "utf8")).replaceAll(
        "__DAEMON_ID_FILE__",
        daemonIdFile
      )
    );
    await chmod(fakeDockerPath, 0o755);

    const projectDir = join(f.project, ".hack");
    const launchId = "launch-daemon-a-01";
    const daemonAEnv = privateCliEnv({
      root: f.root,
      env: {
        PATH: `${join(f.root, "bin")}:/usr/bin:/bin`,
        DOCKER_HOST: "unix:///daemon-a.sock",
      },
    });
    const fpChild = Bun.spawn(
      [
        process.execPath,
        "-e",
        `import { realpath } from "node:fs/promises";
import { dockerEngineSelectionFingerprint } from ${JSON.stringify(join(import.meta.dir, "../src/lib/docker-helper-environment.ts"))};
const cwd = await realpath(${JSON.stringify(projectDir)});
process.stdout.write(await dockerEngineSelectionFingerprint({ env: {}, cwd, launchId: ${JSON.stringify(launchId)} }));`,
      ],
      {
        cwd: f.project,
        env: daemonAEnv,
        stdout: "pipe",
        stderr: "pipe",
        stdin: "ignore",
      }
    );
    expect(await fpChild.exited).toBe(0);
    const savedSelection = await new Response(fpChild.stdout).text();
    const savedDaemonId = dockerDaemonIdentityFingerprint(
      "daemon-a-uuid",
      launchId
    );
    await upsertProjectRuntimeStateEntry({
      projectDir,
      entry: {
        composeProject: "demo",
        launchBranch: null,
        launchComposeBase: "demo",
        envName: null,
        launchId,
        dockerEngineSelection: savedSelection,
        dockerDaemonIdentity: savedDaemonId,
        updatedAt: new Date().toISOString(),
      },
    });

    // 1. Different DOCKER_HOST returning empty `docker ps` stays on Compose.
    await Bun.write(daemonIdFile, "daemon-b-uuid\n");
    const wrongHostStatus = await f.runCli(["status", "--json"], {
      DOCKER_HOST: "unix:///daemon-b.sock",
    });
    expect(wrongHostStatus.exit).toBe(0);
    const wrongHostBody = JSON.parse(wrongHostStatus.stdout) as {
      engine: string;
      engine_source: string;
      engine_reason: string;
      runtime_ok: boolean;
      runtime_error: string | null;
      projects: {
        name: string;
        status: string;
        state: string;
        state_reason: string | null;
        engine: string;
        engine_reason: string;
      }[];
    };
    expect(wrongHostBody.engine).toBe("compose");
    expect(wrongHostBody.engine_source).toBe("default-compose");
    expect(wrongHostBody.engine_reason).toBe("compose_launch_unverified");
    expect(wrongHostBody.runtime_ok).toBe(false);
    expect(wrongHostBody.runtime_error).toContain(
      "different Docker connection"
    );
    const wrongHostDemo = wrongHostBody.projects.find((p) => p.name === "demo");
    expect(wrongHostDemo?.status).toBe("unknown");
    expect(wrongHostDemo?.state).toBe("unknown");
    expect(wrongHostDemo?.state_reason).toBe("observation-unavailable");
    expect(wrongHostDemo?.engine).toBe("compose");
    expect(wrongHostDemo?.engine_reason).toBe("compose_launch_unverified");

    // 2. Same DOCKER_HOST, different daemon ID returning empty `docker ps` stays on Compose.
    await Bun.write(daemonIdFile, "daemon-b-uuid\n");
    const wrongDaemonDown = await f.runCli(["down"], {
      DOCKER_HOST: "unix:///daemon-a.sock",
    });
    expect(wrongDaemonDown.stderr).toContain("different Docker daemon");
    expect(await Bun.file(f.nativeCallsFile).exists()).toBe(false);

    // 3. Matching DOCKER_HOST and matching daemon ID with empty `docker ps`
    // confirms stopped and transitions cleanly to default-native.
    await Bun.write(daemonIdFile, "daemon-a-uuid\n");
    const sameDaemonStatus = await f.runCli(["status", "--json"], {
      DOCKER_HOST: "unix:///daemon-a.sock",
    });
    const sameDaemonBody = JSON.parse(sameDaemonStatus.stdout) as {
      data?: { engine?: string; engine_source?: string };
      engine?: string;
    };
    expect(sameDaemonBody.data?.engine ?? sameDaemonBody.engine).toBe("native");
    expect(sameDaemonBody.data?.engine_source).toBe("default-native");
  },
  60_000
);

test.skipIf(!isAppleSilicon)(
  "CLI unscoped status --json preserves unavailable protected project state when shell daemon succeeds",
  async () => {
    const f = await createDefaultNativeCliFixture({
      composeYaml: "name: demo\nservices:\n  web:\n    image: example/web:1\n",
      dockerScript: `#!/bin/sh
echo "DOCKER_HOST=$DOCKER_HOST :: $*" >> "__CALLS__"
if [ "$DOCKER_HOST" = "unix:///staging-down.sock" ]; then
  echo "staging daemon timed out" >&2
  exit 124
fi
if [ "$1" = "ps" ]; then
  printf '{"ID":"other123456","State":"running","Names":"other-api-1","Status":"Up 2 minutes","Ports":"","Labels":"com.docker.compose.project=other,com.docker.compose.service=api,com.docker.compose.project.working_dir=__OTHER_PROJECT_DIR__"}\n'
  exit 0
fi
if [ "$1" = "inspect" ]; then
  printf '[{"Id":"other123456","Config":{"Labels":{"com.docker.compose.project":"other","com.docker.compose.service":"api","com.docker.compose.project.working_dir":"__OTHER_PROJECT_DIR__"},"Image":"example/api:1"},"State":{"Status":"running","ExitCode":0,"StartedAt":"2026-01-01T00:00:00Z","Health":null},"Memory":0,"Mounts":[],"Tmpfs":null,"NetworkSettings":{"Networks":{}}}]\n'
  exit 0
fi
if [ "$1" = "info" ]; then
  echo "Docker Engine"
  exit 0
fi
exit 0
`,
    });
    const otherProject = join(f.root, "other");
    const otherHackDir = join(otherProject, ".hack");
    await mkdir(otherHackDir, { recursive: true });
    await Bun.write(
      join(otherHackDir, "hack.config.json"),
      `${JSON.stringify({ name: "other" })}\n`
    );
    await Bun.write(
      join(otherHackDir, "docker-compose.yml"),
      "name: other\nservices:\n  api:\n    image: example/api:1\n"
    );
    const fakeDockerPath = join(f.root, "bin", "docker");
    const patchedDocker = (await readFile(fakeDockerPath, "utf8")).replaceAll(
      "__OTHER_PROJECT_DIR__",
      otherHackDir
    );
    await Bun.write(fakeDockerPath, patchedDocker);
    await chmod(fakeDockerPath, 0o755);

    // Register `other` in the isolated registry via a quick status call in `other`.
    const registerOther = Bun.spawn(
      [
        process.execPath,
        join(import.meta.dir, "../index.ts"),
        "status",
        "--json",
      ],
      {
        cwd: otherProject,
        env: privateCliEnv({
          root: f.root,
          env: {
            PATH: `${join(f.root, "bin")}:/usr/bin:/bin`,
            HACK_ASSETS_DIR: join(f.root, "assets"),
            HACK_NO_INTERACTIVE: "1",
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
          },
        }),
        stdout: "pipe",
        stderr: "pipe",
        stdin: "ignore",
      }
    );
    await registerOther.exited;

    await Bun.write(
      join(f.project, ".hack/hack.env.staging.yaml"),
      [
        "version: 1",
        "environment: staging",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    DOCKER_HOST: unix:///staging-down.sock",
        "",
      ].join("\n")
    );
    await upsertProjectRuntimeStateEntry({
      projectDir: join(f.project, ".hack"),
      entry: {
        composeProject: "demo",
        launchBranch: null,
        launchComposeBase: "demo",
        envName: "staging",
        updatedAt: new Date().toISOString(),
      },
    });

    const unscoped = await f.runCli(["status", "--json"]);
    expect(unscoped.exit).toBe(0);
    const body = JSON.parse(unscoped.stdout) as {
      engine: string;
      engine_source: string;
      engine_reason: string;
      runtime_ok: boolean;
      runtime_error: string | null;
      projects: {
        name: string;
        status: string;
        state: string;
        state_reason: string | null;
        engine: string;
        engine_reason: string;
      }[];
    };
    expect(body.engine).toBe("compose");
    expect(body.engine_source).toBe("default-compose");
    expect(body.engine_reason).toBe("compose_launch_unverified");
    expect(body.runtime_ok).toBe(false);
    expect(body.runtime_error).toContain("docker ps timed out");

    const demoRow = body.projects.find((p) => p.name === "demo");
    expect(demoRow).toBeDefined();
    expect(demoRow?.status).toBe("unknown");
    expect(demoRow?.state).toBe("unknown");
    expect(demoRow?.state_reason).toBe("observation-unavailable");
    expect(demoRow?.engine).toBe("compose");
    expect(demoRow?.engine_reason).toBe("compose_launch_unverified");

    const otherRow = body.projects.find((p) => p.name === "other");
    expect(otherRow).toBeDefined();
    expect(otherRow?.status).toBe("running");
    expect(otherRow?.state).toBe("running");
    expect(otherRow?.state_reason).toBeNull();
    expect(otherRow?.engine).toBe("compose");
    expect(otherRow?.engine_reason).toBe("compose_project_running");
  },
  60_000
);
