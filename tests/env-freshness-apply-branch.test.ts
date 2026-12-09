import { afterEach, describe, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  utimes,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { withComposeServiceEnvFingerprints } from "../src/lib/compose-env-fingerprint.ts";
import {
  buildEnvApplyCommand,
  formatStaleEnvSummary,
  inspectComposeInstanceEnvFreshness,
} from "../src/lib/env-freshness.ts";
import { upsertProjectRuntimeStateEntry } from "../src/lib/project-runtime-state.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const CLI = resolve(import.meta.dir, "..", "index.ts");
const tempRoots: string[] = [];

afterEach(async () => {
  for (const root of tempRoots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function makeTempRoot(prefix: string): Promise<string> {
  const root = await mkdtemp(join(tmpdir(), prefix));
  tempRoots.push(root);
  return root;
}

describe("buildEnvApplyCommand", () => {
  test("targets a single service only when one of multiple Compose services is stale", () => {
    expect(
      buildEnvApplyCommand({
        branch: "feat-1",
        staleServices: ["api"],
        runningServices: ["web", "api"],
      })
    ).toBe("hack env apply --branch feat-1 --service api");

    expect(
      buildEnvApplyCommand({
        branch: "feat-1",
        staleServices: ["web", "api"],
        runningServices: ["web", "api"],
      })
    ).toBe("hack env apply --branch feat-1");

    expect(
      buildEnvApplyCommand({
        branch: "feat-1",
        staleServices: ["web"],
        runningServices: ["web"],
      })
    ).toBe("hack env apply --branch feat-1");

    expect(
      buildEnvApplyCommand({
        branch: "feat-1",
        envName: "qa",
        staleServices: ["api"],
        runningServices: ["web", "api"],
        wholeInstanceOnly: true,
      })
    ).toBe("hack env apply --branch feat-1 --env qa");
  });

  test("quotes paths or branch names with spaces", () => {
    expect(
      buildEnvApplyCommand({
        path: "/tmp/my app",
        branch: "feat-1",
        envName: "qa",
      })
    ).toBe("hack env apply --path '/tmp/my app' --branch feat-1 --env qa");
  });
});

describe("inspectComposeInstanceEnvFreshness", () => {
  test("detects overlay edits, ignores comment-only edits when fingerprints match, and falls back to mtime on parse errors without leaking values", async () => {
    const root = await makeTempRoot("hack-env-freshness-unit-");
    const projectRoot = join(root, "app");
    const projectDir = join(projectRoot, ".hack");
    const composeFile = join(projectDir, "docker-compose.yml");
    await mkdir(projectDir, { recursive: true });
    await writeFile(
      join(projectDir, "hack.config.json"),
      JSON.stringify({
        name: "sample",
        internal: { dns: false, tls: false },
      })
    );
    await writeFile(
      composeFile,
      [
        "services:",
        "  web:",
        "    image: alpine:3.22",
        "  worker:",
        "    image: alpine:3.22",
        "",
      ].join("\n")
    );
    const defaultOverlayPath = join(projectDir, "hack.env.default.yaml");
    const localOverlayPath = join(projectDir, "hack.env.local.yaml");
    await writeFile(
      defaultOverlayPath,
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    APP_MODE: dev",
        "  web:",
        "    WEB_FLAG: initial",
        "  worker:",
        "    WORKER_FLAG: steady",
        "",
      ].join("\n")
    );
    await writeFile(
      localOverlayPath,
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  web:",
        "    WEB_FLAG: initial-local",
        "",
      ].join("\n")
    );

    const record = withComposeServiceEnvFingerprints({
      existing: undefined,
      services: ["web", "worker"],
      envByService: {
        web: { APP_MODE: "dev", WEB_FLAG: "initial-local" },
        worker: { APP_MODE: "dev", WORKER_FLAG: "steady" },
      },
    });
    await upsertProjectRuntimeStateEntry({
      projectDir,
      entry: {
        composeProject: "sample--feat-1",
        envName: null,
        updatedAt: new Date().toISOString(),
        launchBranch: "feat-1",
        envProjectName: "sample",
        envFingerprint: record,
      },
    });

    // Fresh immediately after startup.
    const fresh = await inspectComposeInstanceEnvFreshness({
      projectRoot,
      projectDir,
      composeFile,
      composeProject: "sample--feat-1",
      branch: "feat-1",
      projectName: "sample",
      runningServices: ["web", "worker"],
    });
    expect(fresh).toMatchObject({
      stale: false,
      reason: null,
      staleServices: [],
      modifiedSources: [],
      applyCommand: null,
    });

    // Comment-only edit with newer mtime does not falsely mark stale because
    // both running services' fingerprints still match.
    await writeFile(
      localOverlayPath,
      [
        "# harmless comment",
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  web:",
        "    WEB_FLAG: initial-local",
        "",
      ].join("\n")
    );
    const future = new Date(Date.now() + 5000);
    await utimes(localOverlayPath, future, future);

    const stillFresh = await inspectComposeInstanceEnvFreshness({
      projectRoot,
      projectDir,
      composeFile,
      composeProject: "sample--feat-1",
      branch: "feat-1",
      projectName: "sample",
      runningServices: ["web", "worker"],
    });
    expect(stillFresh?.stale).toBe(false);

    // Changing only web's env marks web stale and targets `--service web`.
    const canary = "SECRET_CANARY_VALUE_HACK_3260";
    await writeFile(
      localOverlayPath,
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  web:",
        `    WEB_FLAG: ${canary}`,
        "",
      ].join("\n")
    );
    await utimes(localOverlayPath, future, future);

    const staleOne = await inspectComposeInstanceEnvFreshness({
      projectRoot,
      projectDir,
      composeFile,
      composeProject: "sample--feat-1",
      branch: "feat-1",
      projectName: "sample",
      runningServices: ["web", "worker"],
    });
    expect(staleOne).toMatchObject({
      stale: true,
      reason: "fingerprint_changed",
      staleServices: ["web"],
      applyCommand: "hack env apply --branch feat-1 --service web",
    });
    expect(JSON.stringify(staleOne)).not.toContain(canary);
    expect(JSON.stringify(staleOne)).not.toContain("WEB_FLAG");
    expect(formatStaleEnvSummary(staleOne!)).toBe(
      "Env changed since this instance started (web)"
    );

    // Breaking overlay YAML falls back to mtime detection without echoing content.
    await writeFile(localOverlayPath, `version: [broken ${canary}\n`);
    await utimes(localOverlayPath, future, future);

    const brokenOverlay = await inspectComposeInstanceEnvFreshness({
      projectRoot,
      projectDir,
      composeFile,
      composeProject: "sample--feat-1",
      branch: "feat-1",
      projectName: "sample",
      runningServices: ["web", "worker"],
    });
    expect(brokenOverlay).toMatchObject({
      stale: true,
      reason: "sources_modified",
      staleServices: [],
      modifiedSources: [".hack/hack.env.local.yaml"],
      applyCommand: "hack env apply --branch feat-1",
    });
    expect(JSON.stringify(brokenOverlay)).not.toContain(canary);
  });
});

function buildDockerStub(opts: {
  readonly root: string;
  readonly hackDir: string;
}): string {
  const stateDir = join(opts.root, "state");
  const composeLog = join(opts.root, "compose-log");
  return `#!/bin/sh
set -eu
STATE_DIR=${JSON.stringify(stateDir)}
COMPOSE_LOG=${JSON.stringify(composeLog)}
HACK_DIR=${JSON.stringify(opts.hackDir)}
mkdir -p "$STATE_DIR"

if [ "\${1:-}" = "info" ]; then
  if [ "\${2:-}" = "--format" ]; then
    printf '%s\\n' 'stub-daemon-id'
  else
    printf '%s\\n' 'Server Version: 27.0.0'
  fi
  exit 0
fi

if [ "\${1:-}" = "version" ]; then
  printf '%s\\n' 'Docker version 27.0.0'
  exit 0
fi

if [ "\${1:-}" = "network" ]; then
  if [ "\${2:-}" = "inspect" ]; then
    printf '%s\\n' '[]'
  fi
  exit 0
fi

if [ "\${1:-}" = "ps" ]; then
  for marker in "$STATE_DIR"/*.running; do
    [ -f "$marker" ] || continue
    proj="$(cat "$marker")"
    printf '{"ID":"cid-%s-web","Names":"%s-web-1","State":"running","Status":"Up 1 minute","Ports":"","Image":"alpine:3.22","Labels":"com.docker.compose.project=%s,com.docker.compose.service=web,com.docker.compose.project.working_dir=%s"}\\n' "$proj" "$proj" "$proj" "$HACK_DIR"
    printf '{"ID":"cid-%s-worker","Names":"%s-worker-1","State":"running","Status":"Up 1 minute","Ports":"","Image":"alpine:3.22","Labels":"com.docker.compose.project=%s,com.docker.compose.service=worker,com.docker.compose.project.working_dir=%s"}\\n' "$proj" "$proj" "$proj" "$HACK_DIR"
  done
  exit 0
fi

if [ "\${1:-}" = "inspect" ]; then
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --format) shift 2 ;;
      --format=*) shift ;;
      cid-*)
        id="$1"
        shift
        rest="\${id#cid-}"
        svc="\${rest##*-}"
        proj="\${rest%-*}"
        printf '{"Id":"%s","Config":{"Labels":{"com.docker.compose.project":"%s","com.docker.compose.service":"%s","com.docker.compose.project.working_dir":"%s"},"Image":"alpine:3.22"},"State":{"Status":"running","ExitCode":0,"StartedAt":"2026-01-01T00:00:00Z","Health":null},"Memory":0,"Mounts":[],"Tmpfs":{},"NetworkSettings":{"Networks":{}}}\\n' "$id" "$proj" "$svc" "$HACK_DIR"
        ;;
      *) shift ;;
    esac
  done
  exit 0
fi

if [ "\${1:-}" = "compose" ]; then
  if [ "\${2:-}" = "version" ]; then
    printf '%s\\n' 'Docker Compose version v2.30.0'
    exit 0
  fi
  proj=""
  prev=""
  for arg in "$@"; do
    if [ "$prev" = "-p" ] || [ "$prev" = "--project-name" ]; then
      proj="$arg"
      prev=""
      continue
    fi
    case "$arg" in
      -p|--project-name) prev="$arg" ;;
      --project-name=*) proj="\${arg#--project-name=}" ;;
      *) prev="" ;;
    esac
  done
  printf '%s\\n' "$*" >> "$COMPOSE_LOG"
  case " $* " in
    *" up "*)
      if [ -n "$proj" ]; then
        printf '%s' "$proj" > "$STATE_DIR/$proj.running"
      fi
      exit 0 ;;
    *" down "*)
      if [ -n "$proj" ]; then
        rm -f "$STATE_DIR/$proj.running"
      fi
      exit 0 ;;
    *" ps "*)
      if [ -n "$proj" ] && [ -f "$STATE_DIR/$proj.running" ]; then
        printf '{"ID":"cid-%s-web","Service":"web","Name":"%s-web-1","State":"running","Status":"Up 1 minute","ExitCode":0,"Labels":"com.docker.compose.project=%s,com.docker.compose.service=web,com.docker.compose.project.working_dir=%s"}\\n' "$proj" "$proj" "$proj" "$HACK_DIR"
        printf '{"ID":"cid-%s-worker","Service":"worker","Name":"%s-worker-1","State":"running","Status":"Up 1 minute","ExitCode":0,"Labels":"com.docker.compose.project=%s,com.docker.compose.service=worker,com.docker.compose.project.working_dir=%s"}\\n' "$proj" "$proj" "$proj" "$HACK_DIR"
      fi
      exit 0 ;;
    *)
      exit 0 ;;
  esac
fi

exit 0
`;
}

describe("HACK-3260 CLI stale env detection and hack env apply --branch", () => {
  test("ps, status, and doctor report stale overlay env on a branch instance, and running the named hack env apply --branch command clears the mark", async () => {
    const root = await makeTempRoot("hack-3260-cli-");
    const projectRoot = join(root, "app");
    const hackDir = join(projectRoot, ".hack");
    const binDir = join(root, "bin");
    await mkdir(hackDir, { recursive: true });
    await mkdir(binDir, { recursive: true });

    const dockerStub = join(binDir, "docker");
    await writeFile(dockerStub, buildDockerStub({ root, hackDir }));
    await chmod(dockerStub, 0o755);

    await writeFile(
      join(hackDir, "hack.config.json"),
      JSON.stringify(
        {
          name: "sample",
          dev_host: "sample.hack",
          internal: { dns: false, tls: false },
        },
        null,
        2
      )
    );
    await writeFile(
      join(hackDir, "docker-compose.yml"),
      [
        "services:",
        "  web:",
        "    image: alpine:3.22",
        "  worker:",
        "    image: alpine:3.22",
        "",
      ].join("\n")
    );
    await writeFile(
      join(hackDir, "hack.env.default.yaml"),
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    APP_MODE: dev",
        "  web:",
        "    WEB_FLAG: initial",
        "  worker:",
        "    WORKER_FLAG: initial",
        "",
      ].join("\n")
    );
    const localOverlayPath = join(hackDir, "hack.env.local.yaml");
    await writeFile(
      localOverlayPath,
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  web:",
        "    WEB_FLAG: before-edit",
        "",
      ].join("\n")
    );
    await chmod(localOverlayPath, 0o600);

    async function runCli(args: readonly string[]) {
      const child = Bun.spawn([process.execPath, CLI, ...args], {
        cwd: projectRoot,
        env: privateCliEnv({
          root,
          env: {
            PATH: `${binDir}:/usr/bin:/bin`,
            HACK_RUNTIME_BACKEND: "compose",
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
            HACK_NO_INTERACTIVE: "1",
            NO_COLOR: "1",
          },
        }),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      });
      const [exitCode, stdout, stderr] = await Promise.all([
        child.exited,
        new Response(child.stdout).text(),
        new Response(child.stderr).text(),
      ]);
      return { exitCode, stdout, stderr };
    }

    // 1. Start the branch instance.
    const up = await runCli(["up", "--detach", "--branch", "feat-1", "--json"]);
    expect(up.exitCode, `stdout:\n${up.stdout}\nstderr:\n${up.stderr}`).toBe(0);

    // 2. Immediately after start, ps/status/doctor report fresh env.
    const psBefore = await runCli(["ps", "--branch", "feat-1", "--json"]);
    expect(psBefore.exitCode, psBefore.stderr).toBe(0);
    const psBeforeJson = JSON.parse(psBefore.stdout) as {
      readonly env?: {
        readonly stale: boolean;
        readonly applyCommand: string | null;
      };
    };
    expect(psBeforeJson.env?.stale).toBe(false);
    expect(psBeforeJson.env?.applyCommand).toBeNull();

    const doctorBefore = await runCli(["doctor", "--json"]);
    const doctorBeforeJson = JSON.parse(doctorBefore.stdout) as {
      readonly data: {
        readonly checks: readonly {
          readonly id: string;
          readonly status: string;
          readonly detail: string;
        }[];
      };
    };
    const freshnessBefore = doctorBeforeJson.data.checks.find(
      (c) => c.id === "env freshness"
    );
    expect(freshnessBefore?.status).toBe("ok");

    // 3. Edit the overlay after startup (with a canary value that must never leak).
    const canary = "CANARY_SECRET_OVERLAY_VALUE_3260";
    await writeFile(
      localOverlayPath,
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        `    APP_MODE: ${canary}`,
        "  web:",
        "    WEB_FLAG: after-edit",
        "",
      ].join("\n")
    );
    const future = new Date(Date.now() + 5000);
    await utimes(localOverlayPath, future, future);

    // 4. `hack ps --branch feat-1 --json` marks stale env and names the command.
    const psStale = await runCli(["ps", "--branch", "feat-1", "--json"]);
    expect(psStale.exitCode, psStale.stderr).toBe(0);
    expect(psStale.stdout + psStale.stderr).not.toContain(canary);
    const psStaleJson = JSON.parse(psStale.stdout) as {
      readonly env?: {
        readonly stale: boolean;
        readonly reason: string | null;
        readonly staleServices: readonly string[];
        readonly applyCommand: string | null;
      };
    };
    expect(psStaleJson.env).toMatchObject({
      stale: true,
      reason: "fingerprint_changed",
      applyCommand: "hack env apply --branch feat-1",
    });
    expect(psStaleJson.env?.staleServices).toEqual(["web", "worker"]);

    // Human `hack ps` shows the stale notice and exact apply command.
    const psStaleText = await runCli(["ps", "--branch", "feat-1"]);
    expect(psStaleText.exitCode, psStaleText.stderr).toBe(0);
    expect(psStaleText.stdout).toContain("hack env apply --branch feat-1");
    expect(psStaleText.stdout + psStaleText.stderr).not.toContain(canary);

    // 5. `hack status --json` and `hack status` report the stale branch env + command.
    const statusStale = await runCli(["status", "--json"]);
    expect(statusStale.exitCode, statusStale.stderr).toBe(0);
    expect(statusStale.stdout + statusStale.stderr).not.toContain(canary);
    const statusStaleJson = JSON.parse(statusStale.stdout) as {
      readonly projects: readonly {
        readonly name: string;
        readonly branch_runtime?: readonly {
          readonly branch: string;
          readonly env_freshness?: {
            readonly stale: boolean;
            readonly apply_command: string | null;
          };
        }[];
      }[];
    };
    const sampleStatus = statusStaleJson.projects.find(
      (p) => p.name === "sample"
    );
    const featBranchStatus = sampleStatus?.branch_runtime?.find(
      (b) => b.branch === "feat-1"
    );
    expect(featBranchStatus?.env_freshness).toMatchObject({
      stale: true,
      apply_command: "hack env apply --branch feat-1",
    });

    const statusStaleText = await runCli(["status"]);
    expect(statusStaleText.exitCode, statusStaleText.stderr).toBe(0);
    expect(statusStaleText.stdout).toContain("hack env apply --branch feat-1");
    expect(statusStaleText.stdout + statusStaleText.stderr).not.toContain(
      canary
    );

    // 6. `hack doctor --json` warns on "env freshness" with the exact command.
    const doctorStale = await runCli(["doctor", "--json"]);
    expect(doctorStale.stdout + doctorStale.stderr).not.toContain(canary);
    const doctorStaleJson = JSON.parse(doctorStale.stdout) as {
      readonly data: {
        readonly checks: readonly {
          readonly id: string;
          readonly status: string;
          readonly detail: string;
        }[];
      };
    };
    const freshnessStale = doctorStaleJson.data.checks.find(
      (c) => c.id === "env freshness"
    );
    expect(freshnessStale?.status).toBe("warn");
    expect(freshnessStale?.detail).toContain("hack env apply --branch feat-1");

    // 7. Run the exact apply command named by `ps --json` (dropping leading "hack ").
    const applyCommand = psStaleJson.env?.applyCommand ?? "";
    expect(applyCommand.startsWith("hack ")).toBe(true);
    const applyArgs = applyCommand.slice("hack ".length).split(" ");
    const applyRun = await runCli(applyArgs);
    expect(applyRun.exitCode, applyRun.stderr || applyRun.stdout).toBe(0);

    // Confirm docker compose targeted the branch compose project (`sample--feat-1`).
    const composeLog = await readFile(join(root, "compose-log"), "utf8");
    const branchUpLines = composeLog
      .split("\n")
      .filter(
        (line) => line.includes("-p sample--feat-1") && line.includes(" up ")
      );
    expect(branchUpLines.length).toBeGreaterThanOrEqual(2);

    // 8. Stale mark is now cleared across ps, status, and doctor.
    const psAfter = await runCli(["ps", "--branch", "feat-1", "--json"]);
    expect(psAfter.exitCode, psAfter.stderr).toBe(0);
    const psAfterJson = JSON.parse(psAfter.stdout) as {
      readonly env?: {
        readonly stale: boolean;
        readonly applyCommand: string | null;
      };
    };
    expect(psAfterJson.env?.stale).toBe(false);
    expect(psAfterJson.env?.applyCommand).toBeNull();

    const statusAfter = await runCli(["status", "--json"]);
    expect(statusAfter.exitCode, statusAfter.stderr).toBe(0);
    const statusAfterJson = JSON.parse(statusAfter.stdout) as {
      readonly projects: readonly {
        readonly name: string;
        readonly branch_runtime?: readonly {
          readonly branch: string;
          readonly env_freshness?: {
            readonly stale: boolean;
            readonly apply_command: string | null;
          };
        }[];
      }[];
    };
    const featBranchAfter = statusAfterJson.projects
      .find((p) => p.name === "sample")
      ?.branch_runtime?.find((b) => b.branch === "feat-1");
    expect(featBranchAfter?.env_freshness?.stale).toBe(false);
    expect(featBranchAfter?.env_freshness?.apply_command).toBeNull();

    const doctorAfter = await runCli(["doctor", "--json"]);
    const doctorAfterJson = JSON.parse(doctorAfter.stdout) as {
      readonly data: {
        readonly checks: readonly {
          readonly id: string;
          readonly status: string;
          readonly detail: string;
        }[];
      };
    };
    const freshnessAfter = doctorAfterJson.data.checks.find(
      (c) => c.id === "env freshness"
    );
    expect(freshnessAfter?.status).toBe("ok");
  }, 120_000);
});
