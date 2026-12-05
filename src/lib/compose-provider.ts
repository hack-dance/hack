import { createProjectDockerExec } from "./docker-helper-environment.ts";
import { exec, findExecutableInPath } from "./shell.ts";

/** Best-effort label for the Docker endpoint the CLI would actually use. */
export async function readComposeProvider(opts?: {
  readonly env?: Readonly<Record<string, string>>;
  readonly cwd?: string;
}): Promise<string | null> {
  const docker = findExecutableInPath("docker");
  if (!docker) {
    return null;
  }
  const hasTransportOverride =
    opts?.env !== undefined || opts?.cwd !== undefined;
  const runDocker = hasTransportOverride ? createProjectDockerExec() : exec;
  const binary = hasTransportOverride ? "docker" : docker;
  const options = {
    timeoutMs: 1500,
    maxStdoutBytes: 2048,
    maxStderrBytes: 2048,
    ...(opts?.cwd !== undefined ? { cwd: opts.cwd } : {}),
    ...(opts?.env !== undefined ? { env: opts.env } : {}),
  };
  const [info, context] = await Promise.all([
    runDocker([binary, "info", "--format", "{{.OperatingSystem}}"], options),
    runDocker([binary, "context", "show"], options),
  ]).catch(() => []);
  const system = info?.exitCode === 0 ? info.stdout.trim().toLowerCase() : "";
  if (system.includes("orbstack")) {
    return "OrbStack";
  }
  if (system.includes("docker desktop")) {
    return "Docker Desktop";
  }
  const effectiveHost = opts?.env?.DOCKER_HOST ?? process.env.DOCKER_HOST;
  const effectiveContext =
    opts?.env?.DOCKER_CONTEXT ?? process.env.DOCKER_CONTEXT;
  if (!effectiveHost || effectiveContext) {
    const name = context?.exitCode === 0 ? context.stdout.trim() : "";
    if (name === "orbstack") {
      return "OrbStack";
    }
    if (name === "desktop-linux") {
      return "Docker Desktop";
    }
    if (name === "colima" || name.startsWith("colima-")) {
      return "Colima";
    }
  }
  return info?.exitCode === 0 ? "Docker Engine" : null;
}
