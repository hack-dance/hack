import { afterEach, describe, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rename,
  rm,
  utimes,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { overlayStatusEnvFreshness } from "../src/commands/projects-env-freshness.ts";
import { DAEMON_CLI_VERSION } from "../src/daemon/client.ts";
import { daemonSocketsFitInDir } from "../src/daemon/paths.ts";
import { withComposeServiceEnvFingerprints } from "../src/lib/compose-env-fingerprint.ts";
import {
  buildEnvApplyCommand,
  formatStaleEnvSummary,
  inspectComposeInstanceEnvFreshness,
  inspectNativeInstanceEnvFreshness,
} from "../src/lib/env-freshness.ts";
import {
  createNativeEnvFingerprintEntry,
  saveNativeEnvFingerprint,
} from "../src/lib/native-env-fingerprint-state.ts";
import { upsertProjectRuntimeStateEntry } from "../src/lib/project-runtime-state.ts";
import { runFixtureGit } from "./helpers/fixture-git.ts";
import { privateCliEnv, privateCliHome } from "./helpers/private-cli-env.ts";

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
        engine: "compose",
        branch: "feat-1",
        staleServices: ["api"],
        runningServices: ["web", "api"],
      })
    ).toBe("hack env apply --branch feat-1 --service api");

    expect(
      buildEnvApplyCommand({
        engine: "compose",
        branch: "feat-1",
        staleServices: ["web", "api"],
        runningServices: ["web", "api"],
      })
    ).toBe("hack env apply --branch feat-1");

    expect(
      buildEnvApplyCommand({
        engine: "compose",
        branch: "feat-1",
        staleServices: ["web"],
        runningServices: ["web"],
      })
    ).toBe("hack env apply --branch feat-1");

    expect(
      buildEnvApplyCommand({
        engine: "native",
        branch: "feat-1",
        envName: "qa",
        staleServices: ["api"],
        runningServices: ["web", "api"],
      })
    ).toBe("hack env apply --branch feat-1 --env qa");
  });

  test("quotes paths or branch names with spaces", () => {
    expect(
      buildEnvApplyCommand({
        engine: "compose",
        path: "/tmp/my app",
        branch: "feat-1",
        envName: "qa",
      })
    ).toBe("hack env apply --path '/tmp/my app' --branch feat-1 --env qa");
  });

  test("copying a candidate hint selects the observed engine and preserves each argument", async () => {
    const root = await makeTempRoot("apply-hint-");
    const command = join(root, "team's channel", "hack-next");
    const bundle = join(root, "direct\nbundle", "hack-v5");
    for (const executable of [command, bundle]) {
      await Bun.write(
        executable,
        '#!/bin/sh\nprintf \'%s\\0\' "$0" "$HACK_RUNTIME_BACKEND" "$@"\n'
      );
      await chmod(executable, 0o700);
    }
    const path = join(root, "app's $(exit 1)");
    const selection = {
      path,
      branch: "feat-1",
      envName: "qa",
      staleServices: ["api"],
      runningServices: ["api", "worker"],
    };
    for (const engine of ["compose", "native"] as const) {
      const launcher =
        engine === "compose"
          ? { kind: "hack-next" as const, command, bundle }
          : { kind: "bundle" as const, command: bundle };
      const hint = buildEnvApplyCommand({ ...selection, engine }, launcher);
      expect(hint).not.toContain("\n");
      const proc = Bun.spawn(["/bin/sh", "-c", hint], {
        cwd: root,
        env: privateCliEnv({
          root,
          env: {
            HACK_RUNTIME_BACKEND: engine === "native" ? "compose" : "native",
          },
        }),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
        timeout: 5000,
      });
      const [exit, out, error] = await Promise.all([
        proc.exited,
        new Response(proc.stdout).text(),
        new Response(proc.stderr).text(),
      ]);
      expect({ exit, error }).toEqual({ exit: 0, error: "" });
      expect(out.split("\0")).toEqual([
        launcher.command,
        engine,
        "env",
        "apply",
        "--path",
        path,
        "--branch",
        "feat-1",
        "--env",
        "qa",
        ...(engine === "compose" ? ["--service", "api"] : []),
        "",
      ]);
    }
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

    // A branch slug can occur under multiple Compose owners. A stale running
    // branch must not lend its command to a stopped sibling in a daemon row.
    const sibling = (project: string, state: string) => ({
      branch: "feat-1",
      runtime: {
        project,
        working_dir: projectDir,
        services: ["web", "worker"].map((service) => ({
          service,
          containers: [{ state }],
        })),
      },
    });
    const stopped = sibling("legacy--feat-1", "exited");
    const running = sibling("sample--feat-1", "running");
    const [cached] = await overlayStatusEnvFreshness({
      cwd: projectRoot,
      rows: [
        {
          kind: "registered",
          name: "sample",
          repo_root: projectRoot,
          project_dir: projectDir,
          branch_runtime: [stopped, running],
        },
      ],
    });
    expect(cached).not.toHaveProperty("branch_runtime.0.env_freshness");
    expect(cached).toHaveProperty(
      "branch_runtime.1.env_freshness.apply_command",
      "hack env apply --branch feat-1 --service web"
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
    const root = await realpath(await mkdtemp("/tmp/hack-3260-cli-"));
    tempRoots.push(root);
    const daemon = join(privateCliHome(root), ".hack", "daemon");
    expect(daemonSocketsFitInDir({ dir: daemon, platform: "darwin" })).toBe(
      true
    );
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

    async function runCli(args: readonly string[], candidate = false) {
      const child = Bun.spawn([process.execPath, CLI, ...args], {
        cwd: projectRoot,
        env: privateCliEnv({
          root,
          env: {
            PATH: `${binDir}:/usr/bin:/bin`,
            HACK_RUNTIME_BACKEND: "compose",
            HACK_CANDIDATE_ENTRYPOINT: candidate ? "hack-next" : undefined,
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
            HACK_NO_INTERACTIVE: "1",
            NO_COLOR: "1",
          },
        }),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
        timeout: 15_000,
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

    const statusBranchStale = await runCli([
      "status",
      "--branch",
      "feat-1",
      "--json",
    ]);
    expect(statusBranchStale.exitCode, statusBranchStale.stderr).toBe(0);
    const statusBranchStaleJson = JSON.parse(statusBranchStale.stdout) as {
      readonly branch: string;
      readonly projects: readonly {
        readonly env_freshness?: {
          readonly stale: boolean;
          readonly apply_command: string | null;
        };
      }[];
    };
    expect(statusBranchStaleJson.branch).toBe("feat-1");
    expect(statusBranchStaleJson.projects).toHaveLength(1);
    expect(statusBranchStaleJson.projects[0]?.env_freshness).toMatchObject({
      stale: true,
      apply_command: "hack env apply --branch feat-1",
    });
    expect(statusBranchStale.stdout + statusBranchStale.stderr).not.toContain(
      canary
    );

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

    // Bare hack may be absent or an older stable install on PATH.
    const candidateHint =
      "HACK_RUNTIME_BACKEND=compose ~/.hack-next/bin/hack-next env apply --branch feat-1";
    const candidatePs = await runCli(
      ["ps", "--branch", "feat-1", "--json"],
      true
    );
    expect(candidatePs.exitCode).toBe(0);
    expect(JSON.parse(candidatePs.stdout).env.applyCommand).toBe(candidateHint);
    const candidateStatus = await runCli(
      ["status", "--branch", "feat-1", "--json"],
      true
    );
    expect(candidateStatus.exitCode).toBe(0);
    expect(
      JSON.parse(candidateStatus.stdout).projects[0].env_freshness.apply_command
    ).toBe(candidateHint);
    const candidateDoctor = await runCli(["doctor", "--json"], true);
    const checks = JSON.parse(candidateDoctor.stdout) as typeof doctorStaleJson;
    expect(
      checks.data.checks.find((c) => c.id === "env freshness")?.detail
    ).toContain(candidateHint);
    for (const result of [candidatePs, candidateStatus, candidateDoctor]) {
      expect(result.stdout + result.stderr).not.toContain(canary);
    }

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

  test("status reports the running base in a linked worktree with auto_branch off, directly and from the daemon", async () => {
    const root = await realpath(await mkdtemp("/tmp/hack-wt-env-"));
    tempRoots.push(root);
    const primary = join(root, "primary");
    const worktree = join(root, "linked");
    const hackDir = join(worktree, ".hack");
    const home = join(root, "home");
    const state = join(home, ".hack");
    const daemon = join(state, "daemon");
    const bin = join(root, "bin");
    expect(daemonSocketsFitInDir({ dir: daemon, platform: "darwin" })).toBe(
      true
    );
    await mkdir(primary);
    await mkdir(daemon, { recursive: true });
    await mkdir(bin);
    for (const args of [
      ["init", "-b", "main"],
      ["commit", "--allow-empty", "-m", "fixture"],
      ["worktree", "add", "-b", "feature", worktree],
    ]) {
      const result = await runFixtureGit({ cwd: primary, args });
      expect(result.exitCode, result.stderr).toBe(0);
    }
    for (const checkout of [primary, worktree]) {
      const dir = join(checkout, ".hack");
      await mkdir(dir);
      await writeFile(
        join(dir, "hack.config.json"),
        JSON.stringify({
          name: "sample",
          worktree: { auto_branch: false },
          internal: { dns: false, tls: false },
        })
      );
      const name = checkout === primary ? "sample" : "linked_stack";
      await writeFile(
        join(dir, "docker-compose.yml"),
        `name: ${name}\nservices:\n  web: { image: alpine:3.22 }\n  worker: { image: alpine:3.22 }\n`
      );
    }
    const envFile = join(hackDir, "hack.env.default.yaml");
    const writeMode = (mode: string) =>
      writeFile(
        envFile,
        `version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  web:\n    MODE: ${mode}\n`
      );
    await writeMode("before");
    await writeFile(
      join(state, "projects.json"),
      JSON.stringify({
        version: 1,
        projects: [
          {
            id: "proj-worktree",
            name: "sample",
            repoRoot: primary,
            projectDir: join(primary, ".hack"),
            projectDirName: ".hack",
            createdAt: "2026-01-01T00:00:00.000Z",
            lastSeenAt: "2026-01-01T00:00:00.000Z",
          },
        ],
      })
    );
    await writeFile(join(bin, "docker"), buildDockerStub({ root, hackDir }), {
      mode: 0o755,
    });
    const run = async (cwd: string, ...args: string[]) => {
      const child = Bun.spawn([process.execPath, CLI, ...args], {
        cwd,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
        env: privateCliEnv({
          root,
          home,
          env: {
            PATH: `${bin}:/usr/bin:/bin`,
            HACK_HOME: state,
            HACK_RUNTIME_BACKEND: "compose",
            HACK_NO_INTERACTIVE: "1",
            NO_COLOR: "1",
          },
        }),
      });
      const [exit, out, err] = await Promise.all([
        child.exited,
        new Response(child.stdout).text(),
        new Response(child.stderr).text(),
      ]);
      expect(exit, err).toBe(0);
      expect(out + err).not.toContain("edited-canary");
      return out;
    };
    await run(worktree, "up", "--detach", "--json");
    const snapshot = JSON.parse(
      await run(primary, "projects", "--json", "--no-daemon")
    );
    const [row] = snapshot.projects;
    expect(row.runtime).toBeNull();
    expect(row.branch_runtime).toEqual([]);
    expect(row.branch_copies).toMatchObject([
      {
        branch: null,
        checkout: { root: worktree },
        runtime: { project: "linked_stack" },
      },
    ]);
    expect(row.branch_copies[0]).not.toHaveProperty("env_freshness");
    await writeMode("edited-canary");
    const command = `hack env apply --path ${worktree} --service web`;
    const direct = JSON.parse(await run(primary, "status", "--json"));
    expect(direct.projects[0]).not.toHaveProperty("env_freshness");
    expect(direct.projects[0].branch_copies[0].env_freshness).toMatchObject({
      stale: true,
      stale_services: ["web"],
      apply_command: command,
    });
    expect(await run(primary, "status")).toContain(command);
    let requests = 0;
    const server = Bun.serve({
      unix: join(daemon, "hackd.sock"),
      fetch(request) {
        if (new URL(request.url).pathname === "/v1/status") {
          return Response.json({ version: DAEMON_CLI_VERSION });
        }
        if (new URL(request.url).pathname !== "/v1/projects") {
          return new Response(null, { status: 404 });
        }
        requests++;
        return Response.json({ ...snapshot, from_fixture: true });
      },
    });
    try {
      const cached = JSON.parse(await run(worktree, "status", "--json"));
      expect(requests).toBeGreaterThan(0);
      expect(cached.from_fixture).toBe(true);
      expect(cached.projects[0].branch_copies[0].env_freshness).toMatchObject({
        stale: true,
        apply_command: "hack env apply --service web",
      });
      // Rows can share a root in a daemon snapshot. Never lend the valid
      // copy's refresh command to a stopped or differently owned neighbor.
      const live = row.branch_copies[0];
      row.branch_copies = [
        { ...live, compose_project: "other_stack" },
        {
          ...live,
          runtime: { ...live.runtime, working_dir: join(primary, ".hack") },
        },
        { ...live, checkout: { ...live.checkout, root: primary } },
        { ...live, branch: "feature" },
        { ...live, runtime: null },
        live,
      ];
      const mixed = JSON.parse(await run(primary, "status", "--json"));
      expect(mixed.from_fixture).toBe(true);
      const copies = mixed.projects[0].branch_copies;
      expect(copies).toHaveLength(6);
      for (const copy of copies.slice(0, 5)) {
        expect(copy).not.toHaveProperty("env_freshness");
      }
      expect(copies.at(-1).env_freshness).toMatchObject({
        stale: true,
        stale_services: ["web"],
        apply_command: command,
      });
      row.branch_copies = [live];
      // Keep the snapshot internally consistent while changing the checkout
      // that the advertised refresh command would actually resolve.
      const config = join(hackDir, "hack.config.json");
      const compose = join(hackDir, "docker-compose.yml");
      const native = join(hackDir, "hack.project.json");
      for (const [file, contents] of [
        [config, '{"worktree":{"auto_branch":true}}'],
        [compose, "name: other_stack\nservices: {}\n"],
        [compose, "services: [broken"],
        [native, "{}"],
      ] as const) {
        const original = file === native ? null : await readFile(file);
        await writeFile(file, contents);
        try {
          const changed = JSON.parse(await run(primary, "status", "--json"));
          expect(changed.from_fixture).toBe(true);
          expect(
            changed.projects[0].branch_copies[0],
            contents
          ).not.toHaveProperty("env_freshness");
        } finally {
          if (original) {
            await writeFile(file, original);
          } else {
            await rm(file);
          }
        }
      }
      // A stale registration invalidates the entire daemon response. The
      // fallback must recompute the command using the live checkout.
      row.repo_root = worktree;
      const staleRegistry = JSON.parse(await run(primary, "status", "--json"));
      expect(staleRegistry).not.toHaveProperty("from_fixture");
      expect(
        staleRegistry.projects[0].branch_copies[0].env_freshness
      ).toMatchObject({
        stale: true,
        apply_command: command,
      });
      row.repo_root = primary;
      // A cached copy can still match the registry and the Docker paths
      // after its link to the owning repository has disappeared.
      const link = join(worktree, ".git");
      const parked = join(root, "parked-link");
      await rename(link, parked);
      try {
        const unlinked = JSON.parse(await run(primary, "status", "--json"));
        expect(unlinked.from_fixture).toBe(true);
        expect(unlinked.projects[0].branch_copies[0]).not.toHaveProperty(
          "env_freshness"
        );
      } finally {
        await rename(parked, link);
      }
      row.branch_copies[0].runtime.services[0].containers[0].state = "exited";
      row.branch_copies[0].runtime.services[1].containers[0].state = "exited";
      const stopped = JSON.parse(await run(primary, "status", "--json"));
      expect(stopped.from_fixture).toBe(true);
      expect(stopped.projects[0].branch_copies[0]).not.toHaveProperty(
        "env_freshness"
      );
    } finally {
      await server.stop(true);
    }
    await run(primary, "env", "apply", "--path", worktree, "--service", "web");
    const refreshed = JSON.parse(await run(primary, "status", "--json"));
    expect(refreshed.projects[0].branch_copies[0].env_freshness).toMatchObject({
      stale: false,
      apply_command: null,
    });
    await run(worktree, "down");
  }, 60_000);

  test("status --json emits --path for owning checkouts across outside cwd and nested linked worktrees", async () => {
    const root = await makeTempRoot("hack-3260-worktree-path-");
    const primaryRoot = join(root, "primary");
    const primaryHackDir = join(primaryRoot, ".hack");
    const nestedWorktreeRoot = join(primaryRoot, ".worktrees", "wt-1");
    const nestedWorktreeHackDir = join(nestedWorktreeRoot, ".hack");
    const outsideDir = join(root, "outside");
    const binDir = join(root, "bin");
    const homeDir = join(root, "home");

    await mkdir(primaryHackDir, { recursive: true });
    await mkdir(nestedWorktreeHackDir, { recursive: true });
    await mkdir(outsideDir, { recursive: true });
    await mkdir(binDir, { recursive: true });
    await mkdir(join(homeDir, ".hack"), { recursive: true });

    const composeYaml = [
      "services:",
      "  web:",
      "    image: alpine:3.22",
      "",
    ].join("\n");
    const configJson = JSON.stringify(
      {
        name: "sample",
        dev_host: "sample.hack",
        internal: { dns: false, tls: false },
      },
      null,
      2
    );
    await writeFile(join(primaryHackDir, "hack.config.json"), configJson);
    await writeFile(join(primaryHackDir, "docker-compose.yml"), composeYaml);
    await writeFile(
      join(nestedWorktreeHackDir, "hack.config.json"),
      configJson
    );
    await writeFile(
      join(nestedWorktreeHackDir, "docker-compose.yml"),
      composeYaml
    );

    // Record base fingerprint for primary checkout, then mutate primary env.
    await writeFile(
      join(primaryHackDir, "hack.env.default.yaml"),
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    MODE: base-v1",
        "",
      ].join("\n")
    );
    await upsertProjectRuntimeStateEntry({
      projectDir: primaryHackDir,
      entry: {
        composeProject: "sample",
        envName: null,
        updatedAt: new Date().toISOString(),
        launchBranch: null,
        envProjectName: "sample",
        envFingerprint: withComposeServiceEnvFingerprints({
          existing: undefined,
          services: ["web"],
          envByService: { web: { MODE: "base-v1" } },
        }),
      },
    });
    await writeFile(
      join(primaryHackDir, "hack.env.default.yaml"),
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    MODE: base-v2",
        "",
      ].join("\n")
    );

    // Record branch fingerprint for nested worktree, then mutate worktree env.
    await writeFile(
      join(nestedWorktreeHackDir, "hack.env.default.yaml"),
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    MODE: wt-v1",
        "",
      ].join("\n")
    );
    await upsertProjectRuntimeStateEntry({
      projectDir: nestedWorktreeHackDir,
      entry: {
        composeProject: "sample--wt-1",
        envName: null,
        updatedAt: new Date().toISOString(),
        launchBranch: "wt-1",
        envProjectName: "sample",
        envFingerprint: withComposeServiceEnvFingerprints({
          existing: undefined,
          services: ["web"],
          envByService: { web: { MODE: "wt-v1" } },
        }),
      },
    });
    await writeFile(
      join(nestedWorktreeHackDir, "hack.env.default.yaml"),
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    MODE: wt-v2",
        "",
      ].join("\n")
    );

    // Register the primary project in the isolated registry.
    await writeFile(
      join(homeDir, ".hack", "projects.json"),
      JSON.stringify(
        {
          version: 1,
          projects: [
            {
              id: "proj-sample-wt",
              name: "sample",
              repoRoot: primaryRoot,
              projectDirName: ".hack",
              projectDir: primaryHackDir,
              devHost: "sample.hack",
              createdAt: "2026-01-01T00:00:00.000Z",
              updatedAt: "2026-01-01T00:00:00.000Z",
            },
          ],
        },
        null,
        2
      )
    );

    // Fake docker reporting base running in primaryHackDir and wt-1 in nestedWorktreeHackDir.
    const dockerStub = join(binDir, "docker");
    await writeFile(
      dockerStub,
      `#!/bin/sh
if [ "$1" = "info" ]; then
  if [ "$2" = "--format" ]; then
    printf '%s\\n' 'stub-daemon-id'
  else
    printf '%s\\n' 'Server Version: 27.0.0'
  fi
  exit 0
fi
if [ "$1" = "ps" ]; then
  printf '{"ID":"cid-base","Names":"sample-web-1","State":"running","Status":"Up 1m","Ports":"","Image":"alpine:3.22","Labels":"com.docker.compose.project=sample,com.docker.compose.service=web,com.docker.compose.project.working_dir=%s"}\\n' ${JSON.stringify(primaryHackDir)}
  printf '{"ID":"cid-wt","Names":"sample--wt-1-web-1","State":"running","Status":"Up 1m","Ports":"","Image":"alpine:3.22","Labels":"com.docker.compose.project=sample--wt-1,com.docker.compose.service=web,com.docker.compose.project.working_dir=%s"}\\n' ${JSON.stringify(nestedWorktreeHackDir)}
  exit 0
fi
if [ "$1" = "inspect" ]; then
  shift
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --format) shift 2 ;;
      --format=*) shift ;;
      cid-base)
        shift
        printf '{"Id":"cid-base","Config":{"Labels":{"com.docker.compose.project":"sample","com.docker.compose.service":"web","com.docker.compose.project.working_dir":"%s"},"Image":"alpine:3.22"},"State":{"Status":"running","ExitCode":0,"StartedAt":"2026-01-01T00:00:00Z","Health":null},"Memory":0,"Mounts":[],"Tmpfs":{},"NetworkSettings":{"Networks":{}}}\\n' ${JSON.stringify(primaryHackDir)}
        ;;
      cid-wt)
        shift
        printf '{"Id":"cid-wt","Config":{"Labels":{"com.docker.compose.project":"sample--wt-1","com.docker.compose.service":"web","com.docker.compose.project.working_dir":"%s"},"Image":"alpine:3.22"},"State":{"Status":"running","ExitCode":0,"StartedAt":"2026-01-01T00:00:00Z","Health":null},"Memory":0,"Mounts":[],"Tmpfs":{},"NetworkSettings":{"Networks":{}}}\\n' ${JSON.stringify(nestedWorktreeHackDir)}
        ;;
      *) shift ;;
    esac
  done
  exit 0
fi
exit 0
`
    );
    await chmod(dockerStub, 0o755);

    const runStatus = async (cwd: string) => {
      const proc = Bun.spawn([process.execPath, CLI, "status", "--json"], {
        cwd,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
        env: privateCliEnv({
          root,
          home: homeDir,
          env: {
            HACK_HOME: join(homeDir, ".hack"),
            HACK_RUNTIME_BACKEND: "compose",
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
            HACK_NO_INTERACTIVE: "1",
            NO_COLOR: "1",
            PATH: `${binDir}:/usr/bin:/bin`,
          },
        }),
      });
      const [stdout, stderr, exitCode] = await Promise.all([
        new Response(proc.stdout).text(),
        new Response(proc.stderr).text(),
        proc.exited,
      ]);
      expect(exitCode, stderr).toBe(0);
      return JSON.parse(stdout) as {
        readonly projects: readonly {
          readonly name: string;
          readonly env_freshness?: {
            readonly stale: boolean;
            readonly apply_command: string | null;
          };
          readonly branch_runtime?: readonly {
            readonly branch: string;
            readonly env_freshness?: {
              readonly stale: boolean;
              readonly apply_command: string | null;
            };
          }[];
        }[];
      };
    };

    // 1. From outside both checkouts: both commands use --path for their owning checkout, never --project.
    const fromOutside = await runStatus(outsideDir);
    const outsideSample = fromOutside.projects.find((p) => p.name === "sample");
    expect(outsideSample?.env_freshness?.apply_command).toBe(
      `hack env apply --path ${primaryRoot}`
    );
    expect(
      outsideSample?.branch_runtime?.find((b) => b.branch === "wt-1")
        ?.env_freshness?.apply_command
    ).toBe(`hack env apply --path ${nestedWorktreeRoot} --branch wt-1`);

    // 2. From inside the nested linked worktree:
    //    - primary base instance still gets --path <primaryRoot> (not bare `hack env apply`)
    //    - worktree's own branch instance omits --path and uses `--branch wt-1`
    const fromNestedWorktree = await runStatus(nestedWorktreeRoot);
    const nestedSample = fromNestedWorktree.projects.find(
      (p) => p.name === "sample"
    );
    expect(nestedSample?.env_freshness?.apply_command).toBe(
      `hack env apply --path ${primaryRoot}`
    );
    expect(
      nestedSample?.branch_runtime?.find((b) => b.branch === "wt-1")
        ?.env_freshness?.apply_command
    ).toBe("hack env apply --branch wt-1");
  }, 60_000);
});

describe("inspectNativeInstanceEnvFreshness overlays and legacy keychain safety", () => {
  test("respects recorded native overlay selection and resolves project default overlay when selection omits overlay", async () => {
    const root = await makeTempRoot("hack-3260-native-overlay-");
    const hackDir = join(root, ".hack");
    await mkdir(hackDir, { recursive: true });
    await writeFile(
      join(hackDir, "hack.config.json"),
      JSON.stringify(
        {
          name: "sample",
          dev_host: "sample.hack",
          env: { defaultOverlay: "staging" },
        },
        null,
        2
      )
    );
    await writeFile(
      join(hackDir, "docker-compose.yml"),
      ["services:", "  web:", "    image: alpine:3.22", ""].join("\n")
    );
    await writeFile(
      join(hackDir, "hack.env.default.yaml"),
      [
        "version: 1",
        "environment: default",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    MODE: base",
        "",
      ].join("\n")
    );
    await writeFile(
      join(hackDir, "hack.env.staging.yaml"),
      [
        "version: 1",
        "environment: staging",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    MODE: staging-v1",
        "",
      ].join("\n")
    );

    const run = "a".repeat(32);
    const fingerprint = withComposeServiceEnvFingerprints({
      existing: undefined,
      services: ["web"],
      envByService: { web: { MODE: "staging-v1" } },
    });

    // Explicit overlay recorded on native image run.
    await saveNativeEnvFingerprint(
      { projectDir: hackDir, owner: "image", branch: null },
      createNativeEnvFingerprintEntry({
        owner: "image",
        run,
        fingerprint,
        selection: { overlay: "staging" },
      })
    );
    const freshExplicit = await inspectNativeInstanceEnvFreshness({
      projectRoot: root,
      projectDir: hackDir,
      owner: "image",
      branch: null,
      run,
      runningServices: ["web"],
    });
    expect(freshExplicit?.stale).toBe(false);
    expect(freshExplicit?.envName).toBe("staging");

    // Mutate staging overlay -> stale and command includes `--env staging`.
    await writeFile(
      join(hackDir, "hack.env.staging.yaml"),
      [
        "version: 1",
        "environment: staging",
        "secretsprovider: project_key",
        "values:",
        "  global:",
        "    MODE: staging-v2",
        "",
      ].join("\n")
    );
    const staleExplicit = await inspectNativeInstanceEnvFreshness({
      projectRoot: root,
      projectDir: hackDir,
      owner: "image",
      branch: null,
      run,
      runningServices: ["web"],
    });
    expect(staleExplicit).toMatchObject({
      stale: true,
      reason: "fingerprint_changed",
      envName: "staging",
      applyCommand: "hack env apply --env staging",
    });

    // Omitted overlay (default selection) resolves `env.defaultOverlay` ("staging").
    await saveNativeEnvFingerprint(
      { projectDir: hackDir, owner: "authored", branch: null },
      createNativeEnvFingerprintEntry({
        owner: "authored",
        run,
        fingerprint,
        selection: {},
      })
    );
    const staleDefault = await inspectNativeInstanceEnvFreshness({
      projectRoot: root,
      projectDir: hackDir,
      owner: "authored",
      branch: null,
      run,
      runningServices: ["web"],
    });
    expect(staleDefault).toMatchObject({
      stale: true,
      reason: "fingerprint_changed",
      envName: "staging",
      applyCommand: "hack env apply --env staging",
    });
  });

  test("skips legacy Keychain resolution and falls back to env file mtime when hack.env.json declares keychain vars", async () => {
    const root = await makeTempRoot("hack-3260-legacy-keychain-");
    const hackDir = join(root, ".hack");
    await mkdir(hackDir, { recursive: true });
    await writeFile(
      join(hackDir, "docker-compose.yml"),
      ["services:", "  web:", "    image: alpine:3.22", ""].join("\n")
    );
    const contractPath = join(hackDir, "hack.env.json");
    await writeFile(
      contractPath,
      JSON.stringify(
        {
          version: 1,
          vars: [
            {
              key: "SYNTHETIC_SECRET",
              required: true,
              source: "keychain",
              services: ["web"],
            },
          ],
        },
        null,
        2
      )
    );
    const envPath = join(hackDir, ".env");
    await writeFile(envPath, "PLAIN_FLAG=one\n");

    const past = new Date(Date.now() - 60_000);
    await utimes(contractPath, past, past);

    await upsertProjectRuntimeStateEntry({
      projectDir: hackDir,
      entry: {
        composeProject: "sample",
        envName: null,
        updatedAt: new Date().toISOString(),
        launchBranch: null,
        envProjectName: "sample",
        envFingerprint: withComposeServiceEnvFingerprints({
          existing: undefined,
          services: ["web"],
          envByService: { web: { PLAIN_FLAG: "one" } },
        }),
      },
    });

    const future = new Date(Date.now() + 60_000);
    await utimes(envPath, future, future);

    const freshness = await inspectComposeInstanceEnvFreshness({
      projectRoot: root,
      projectDir: hackDir,
      composeProject: "sample",
      branch: null,
      runningServices: ["web"],
    });
    expect(freshness).toMatchObject({
      stale: true,
      reason: "sources_modified",
      modifiedSources: [".hack/.env"],
      applyCommand: "hack env apply",
    });
  });
});
