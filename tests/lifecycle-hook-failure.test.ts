import { afterEach, describe, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  buildHintOnlyLifecycleHookFailure,
  buildLifecycleHookErrorDetail,
  buildLifecycleHookFailureInfo,
  buildNativeLifecycleHookErrorPayload,
  createLifecycleStderrTailBuffer,
  extractExplicitLifecycleHookHint,
  extractLifecycleHookHint,
  formatLifecycleHookErrorMessage,
  isHumanActionLifecycleExitCode,
  LIFECYCLE_HUMAN_ACTION_EXIT_CODE,
  lifecycleHookErrorCode,
  sanitizeLifecycleStderrLine,
} from "../src/lib/lifecycle-hook-failure.ts";

const REPO_ROOT = resolve(import.meta.dir, "..");
const CLI_ENTRY = resolve(REPO_ROOT, "index.ts");
const CLI_TIMEOUT_MS = 30_000;

const tempDirs: string[] = [];

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) {
      await rm(dir, { recursive: true, force: true });
    }
  }
});

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function createHookProjectFixture(opts: {
  readonly lifecycle: Record<string, unknown>;
}): Promise<{
  readonly root: string;
  readonly homeDir: string;
  readonly hackHomeDir: string;
  readonly binDir: string;
  readonly dockerLogPath: string;
}> {
  const root = await makeTempDir("hack-3244-hook-");
  const homeDir = join(root, "home");
  const hackHomeDir = join(root, "hack-home");
  const binDir = join(root, "bin");
  const projectDir = join(root, ".hack");
  const dockerLogPath = join(root, "docker.log");

  await mkdir(homeDir, { recursive: true });
  await mkdir(hackHomeDir, { recursive: true });
  await mkdir(binDir, { recursive: true });
  await mkdir(projectDir, { recursive: true });

  await writeFile(
    join(projectDir, "docker-compose.yml"),
    "services:\n  web:\n    image: alpine:latest\n"
  );
  await writeFile(
    join(projectDir, "hack.config.json"),
    `${JSON.stringify(
      {
        name: "hook-preflight-demo",
        dev_host: "hook-preflight-demo.hack",
        lifecycle: opts.lifecycle,
      },
      null,
      2
    )}\n`
  );

  // Fake docker CLI: logs every invocation and reports healthy engine info/ps
  // without touching a real Docker daemon.
  const dockerShim = `#!/bin/sh
printf '%s\\n' "$*" >> ${JSON.stringify(dockerLogPath)}
case "$1" in
  info)
    if [ "$2" = "--format" ]; then
      printf 'fake-engine-id\\n'
    fi
    exit 0
    ;;
  context)
    printf 'default\\n'
    exit 0
    ;;
  network)
    exit 0
    ;;
  compose)
    for arg in "$@"; do
      if [ "$arg" = "ps" ]; then
        exit 0
      fi
    done
    exit 0
    ;;
esac
exit 0
`;
  const dockerPath = join(binDir, "docker");
  await writeFile(dockerPath, dockerShim);
  await chmod(dockerPath, 0o755);

  return { root, homeDir, hackHomeDir, binDir, dockerLogPath };
}

async function runCli(opts: {
  readonly cwd: string;
  readonly homeDir: string;
  readonly hackHomeDir: string;
  readonly binDir: string;
  readonly args: readonly string[];
}): Promise<{
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
}> {
  const proc = Bun.spawn([process.execPath, CLI_ENTRY, ...opts.args], {
    cwd: opts.cwd,
    env: {
      PATH: `${opts.binDir}:${process.env.PATH ?? "/usr/bin:/bin"}`,
      HOME: opts.homeDir,
      HACK_HOME: opts.hackHomeDir,
      HACK_RUNTIME_BACKEND: "compose",
      HACK_DAEMON_AUTOSTART_DISABLE: "1",
      HACK_NO_INTERACTIVE: "1",
      NO_COLOR: "1",
    },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

describe("lifecycle-hook-failure helpers", () => {
  test("sanitizes ANSI escapes and bounds stderr tail to 10 non-empty lines", () => {
    expect(
      sanitizeLifecycleStderrLine("\u001b[31mError:\u001b[0m expired\r")
    ).toBe("Error: expired");

    const buffer = createLifecycleStderrTailBuffer();
    buffer.push("   ");
    for (let i = 1; i <= 14; i += 1) {
      buffer.push(`stderr line ${i}`);
    }
    expect(buffer.lines()).toEqual([
      "stderr line 5",
      "stderr line 6",
      "stderr line 7",
      "stderr line 8",
      "stderr line 9",
      "stderr line 10",
      "stderr line 11",
      "stderr line 12",
      "stderr line 13",
      "stderr line 14",
    ]);
  });

  test("extracts explicit HACK_HINT over trailing stderr lines", () => {
    expect(
      extractLifecycleHookHint([
        "Credential check failed.",
        "HACK_HINT: Run 'aws sso login --profile dev', then re-run 'hack up'.",
        "trailing noise",
      ])
    ).toBe("Run 'aws sso login --profile dev', then re-run 'hack up'.");

    expect(
      extractLifecycleHookHint([
        "line 1",
        "line 2",
        "SSO expired",
        "Run: aws sso login --profile dev",
      ])
    ).toBe("line 2 | SSO expired | Run: aws sso login --profile dev");
  });

  test("maps exit code 80 to E_LIFECYCLE_HUMAN_REQUIRED with non-retryable detail", () => {
    expect(LIFECYCLE_HUMAN_ACTION_EXIT_CODE).toBe(80);
    expect(isHumanActionLifecycleExitCode(80)).toBe(true);
    expect(isHumanActionLifecycleExitCode(1)).toBe(false);
    expect(lifecycleHookErrorCode(80)).toBe("E_LIFECYCLE_HUMAN_REQUIRED");
    expect(lifecycleHookErrorCode(1)).toBe("E_LIFECYCLE_FAILED");

    const failure = buildLifecycleHookFailureInfo({
      phaseTitle: "Lifecycle (up before)",
      hookName: "sso-check",
      exitCode: 80,
      stderrTail: [
        "SSO session expired.",
        "HACK_HINT: Run 'aws sso login --profile dev'",
      ],
    });
    expect(failure.humanActionRequired).toBe(true);
    expect(failure.hint).toBe("Run 'aws sso login --profile dev'");
    expect(
      formatLifecycleHookErrorMessage({
        fallbackMessage: "fallback",
        failure,
      })
    ).toContain("requires human action (exit 80); do not retry automatically.");
    expect(
      buildLifecycleHookErrorDetail({
        exitCode: 80,
        failure,
        phase: "before",
      })
    ).toEqual({
      exitCode: 80,
      phase: "before",
      hook: "sso-check",
      humanActionRequired: true,
      retryable: false,
      hint: "Run 'aws sso login --profile dev'",
      stderrTail: [
        "SSO session expired.",
        "HACK_HINT: Run 'aws sso login --profile dev'",
      ],
    });
  });

  test("native hook error payload exposes only explicit HACK_HINT on exit 80 for both before and after phases", () => {
    expect(
      extractExplicitLifecycleHookHint(["secret-token", "expired session"])
    ).toBeNull();
    expect(
      extractExplicitLifecycleHookHint([
        "secret-token",
        "HACK_HINT: Run 'aws sso login'",
      ])
    ).toBe("Run 'aws sso login'");

    const afterWithHint = buildNativeLifecycleHookErrorPayload({
      phase: "after",
      phaseLabel: "Lifecycle (native up after)",
      exitCode: 80,
      stderrTail: ["raw-secret-line", "HACK_HINT: Approve browser prompt"],
      defaultFailedMessage:
        "Native up lifecycle readiness hook failed; values omitted.",
    });
    expect(afterWithHint).toEqual({
      code: "E_LIFECYCLE_HUMAN_REQUIRED",
      message:
        "Lifecycle (native up after) requires human action (exit 80); do not retry automatically. Approve browser prompt",
      detail: {
        exitCode: 80,
        phase: "after",
        humanActionRequired: true,
        retryable: false,
        hint: "Approve browser prompt",
      },
    });
    expect(JSON.stringify(afterWithHint)).not.toContain("raw-secret-line");

    const afterWithoutHint = buildNativeLifecycleHookErrorPayload({
      phase: "after",
      phaseLabel: "Lifecycle (native up after)",
      exitCode: 80,
      stderrTail: ["raw-secret-line"],
      defaultFailedMessage:
        "Native up lifecycle readiness hook failed; values omitted.",
    });
    expect(afterWithoutHint).toEqual({
      code: "E_LIFECYCLE_HUMAN_REQUIRED",
      message:
        "Lifecycle (native up after) requires human action (exit 80); values omitted.",
      detail: {
        exitCode: 80,
        phase: "after",
        humanActionRequired: true,
        retryable: false,
      },
    });
    expect(JSON.stringify(afterWithoutHint)).not.toContain("raw-secret-line");

    const afterRegularFail = buildNativeLifecycleHookErrorPayload({
      phase: "after",
      phaseLabel: "Lifecycle (native up after)",
      exitCode: 1,
      stderrTail: ["HACK_HINT: ignored on exit 1"],
      defaultFailedMessage:
        "Native up lifecycle readiness hook failed; values omitted.",
    });
    expect(afterRegularFail).toEqual({
      code: "E_LIFECYCLE_FAILED",
      message: "Native up lifecycle readiness hook failed; values omitted.",
    });

    expect(
      buildHintOnlyLifecycleHookFailure({
        phaseTitle: "Native host before hook",
        exitCode: 80,
        hint: "Run sso login",
      })
    ).toEqual({
      phaseTitle: "Native host before hook",
      hookName: "",
      exitCode: 80,
      humanActionRequired: true,
      stderrTail: [],
      hint: "Run sso login",
    });
  });
});

describe("HACK-3244 preflight hook CLI behavior", () => {
  test(
    "regular exit 1 hook includes last stderr lines in both CLI and --json output",
    async () => {
      const fixture = await createHookProjectFixture({
        lifecycle: {
          up: {
            before: [
              {
                name: "check-creds",
                command:
                  "echo 'AWS token expired' >&2; echo 'Run: aws sso login --profile dev' >&2; exit 1",
              },
            ],
          },
        },
      });

      const jsonRun = await runCli({
        cwd: fixture.root,
        homeDir: fixture.homeDir,
        hackHomeDir: fixture.hackHomeDir,
        binDir: fixture.binDir,
        args: ["up", "--detach", "--json"],
      });
      expect(jsonRun.exitCode).toBe(1);
      const payload = JSON.parse(jsonRun.stdout);
      expect(payload).toMatchObject({
        ok: false,
        error: {
          code: "E_LIFECYCLE_FAILED",
          message: "Lifecycle (up before) failed (exit 1)",
          detail: {
            exitCode: 1,
            phase: "before",
            hook: "check-creds",
            hint: "AWS token expired | Run: aws sso login --profile dev",
            stderrTail: [
              "AWS token expired",
              "Run: aws sso login --profile dev",
            ],
          },
        },
      });

      const humanRun = await runCli({
        cwd: fixture.root,
        homeDir: fixture.homeDir,
        hackHomeDir: fixture.hackHomeDir,
        binDir: fixture.binDir,
        args: ["up", "--detach"],
      });
      expect(humanRun.exitCode).toBe(1);
      expect(humanRun.stderr).toContain("last stderr:");
      expect(humanRun.stderr).toContain("AWS token expired");
      expect(humanRun.stderr).toContain("Run: aws sso login --profile dev");

      const dockerLog = await readFile(fixture.dockerLogPath, "utf8").catch(
        () => ""
      );
      expect(dockerLog).not.toContain("compose up");
    },
    CLI_TIMEOUT_MS
  );

  test(
    "exit 80 returns E_LIFECYCLE_HUMAN_REQUIRED with hint in hack up --json and omits retry in CLI output",
    async () => {
      const fixture = await createHookProjectFixture({
        lifecycle: {
          up: {
            before: [
              {
                name: "sso-guard",
                command:
                  "echo 'SSO credentials expired' >&2; echo 'HACK_HINT: Sign in with: aws sso login --profile dev' >&2; exit 80",
              },
            ],
          },
        },
      });

      const jsonRun = await runCli({
        cwd: fixture.root,
        homeDir: fixture.homeDir,
        hackHomeDir: fixture.hackHomeDir,
        binDir: fixture.binDir,
        args: ["up", "--detach", "--json"],
      });
      expect(jsonRun.exitCode).toBe(80);
      const payload = JSON.parse(jsonRun.stdout);
      expect(payload).toMatchObject({
        ok: false,
        error: {
          code: "E_LIFECYCLE_HUMAN_REQUIRED",
          detail: {
            exitCode: 80,
            phase: "before",
            hook: "sso-guard",
            humanActionRequired: true,
            retryable: false,
            hint: "Sign in with: aws sso login --profile dev",
            stderrTail: [
              "SSO credentials expired",
              "HACK_HINT: Sign in with: aws sso login --profile dev",
            ],
          },
        },
      });
      expect(payload.error.message).toContain(
        "Sign in with: aws sso login --profile dev"
      );

      const humanRun = await runCli({
        cwd: fixture.root,
        homeDir: fixture.homeDir,
        hackHomeDir: fixture.hackHomeDir,
        binDir: fixture.binDir,
        args: ["up", "--detach"],
      });
      expect(humanRun.exitCode).toBe(80);
      expect(humanRun.stderr).toContain(
        "human action required (before, sso-guard, exit 80)"
      );
      expect(humanRun.stderr).toContain(
        "Sign in with: aws sso login --profile dev"
      );
      expect(humanRun.stderr).not.toContain("retry this start");

      const dockerLog = await readFile(fixture.dockerLogPath, "utf8").catch(
        () => ""
      );
      expect(dockerLog).not.toContain("compose up");
    },
    CLI_TIMEOUT_MS
  );

  test(
    "hack restart stops at exit 80 up.before hook without starting Compose",
    async () => {
      const fixture = await createHookProjectFixture({
        lifecycle: {
          up: {
            before: [
              {
                name: "sso-guard",
                command:
                  "echo 'Please run: aws sso login --profile dev' >&2; exit 80",
              },
            ],
          },
        },
      });

      const restartRun = await runCli({
        cwd: fixture.root,
        homeDir: fixture.homeDir,
        hackHomeDir: fixture.hackHomeDir,
        binDir: fixture.binDir,
        args: ["restart", "--json"],
      });
      expect(restartRun.exitCode).toBe(80);
      const payload = JSON.parse(restartRun.stdout);
      expect(payload).toMatchObject({
        ok: false,
        error: {
          code: "E_LIFECYCLE_HUMAN_REQUIRED",
          detail: {
            exitCode: 80,
            phase: "up",
            hookPhase: "before",
            hook: "sso-guard",
            humanActionRequired: true,
            retryable: false,
            hint: "Please run: aws sso login --profile dev",
            stderrTail: ["Please run: aws sso login --profile dev"],
          },
        },
      });

      const dockerLog = await readFile(fixture.dockerLogPath, "utf8").catch(
        () => ""
      );
      expect(dockerLog).not.toContain(" up ");
      expect(dockerLog).not.toContain(" up\n");
    },
    CLI_TIMEOUT_MS
  );

  test(
    "hack restart stops immediately at exit 80 down.before hook without continuing to up phase",
    async () => {
      const markerPath = join(
        await makeTempDir("hack-3244-marker-"),
        "up-ran.txt"
      );
      const fixture = await createHookProjectFixture({
        lifecycle: {
          down: {
            before: [
              {
                name: "confirm-drain",
                command:
                  "echo 'HACK_HINT: Complete manual drain before restarting' >&2; exit 80",
              },
            ],
          },
          up: {
            before: [
              {
                name: "should-not-run",
                command: `echo ran > ${JSON.stringify(markerPath)}`,
              },
            ],
          },
        },
      });

      const restartRun = await runCli({
        cwd: fixture.root,
        homeDir: fixture.homeDir,
        hackHomeDir: fixture.hackHomeDir,
        binDir: fixture.binDir,
        args: ["restart", "--json"],
      });
      expect(restartRun.exitCode).toBe(80);
      const payload = JSON.parse(restartRun.stdout);
      expect(payload).toMatchObject({
        ok: false,
        error: {
          code: "E_LIFECYCLE_HUMAN_REQUIRED",
          detail: {
            exitCode: 80,
            phase: "down",
            hookPhase: "before",
            hook: "confirm-drain",
            humanActionRequired: true,
            retryable: false,
            hint: "Complete manual drain before restarting",
            stderrTail: ["HACK_HINT: Complete manual drain before restarting"],
          },
        },
      });

      const upRan = await readFile(markerPath, "utf8").catch(() => null);
      expect(upRan).toBeNull();
    },
    CLI_TIMEOUT_MS
  );
});
