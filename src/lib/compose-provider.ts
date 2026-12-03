import { exec, findExecutableInPath } from "./shell.ts";

/** Best-effort label for the Docker endpoint the CLI would actually use. */
export async function readComposeProvider(): Promise<string | null> {
  const docker = findExecutableInPath("docker");
  if (!docker) {
    return null;
  }
  const options = {
    timeoutMs: 1500,
    maxStdoutBytes: 2048,
    maxStderrBytes: 2048,
  };
  const [info, context] = await Promise.all([
    exec([docker, "info", "--format", "{{.OperatingSystem}}"], options),
    exec([docker, "context", "show"], options),
  ]).catch(() => []);
  const system = info?.exitCode === 0 ? info.stdout.trim().toLowerCase() : "";
  if (system.includes("orbstack")) {
    return "OrbStack";
  }
  if (system.includes("docker desktop")) {
    return "Docker Desktop";
  }
  if (!process.env.DOCKER_HOST || process.env.DOCKER_CONTEXT) {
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
