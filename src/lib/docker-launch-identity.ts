import { CliUsageError } from "../cli/command.ts";
import {
  DOCKER_DAEMON_ID_TIMEOUT_MS,
  type DockerDaemonObservation,
  dockerDaemonIdentityFingerprint,
  dockerEngineSelectionFingerprint,
  readDockerDaemonIdentity,
} from "./docker-helper-environment.ts";
import type { ProjectRuntimeStateEntry } from "./project-runtime-state.ts";
import type { exec } from "./shell.ts";

export type AdmittedDockerDaemon = Exclude<
  DockerDaemonObservation,
  { kind: "unverified" }
>;

const FINGERPRINT = /^[a-f0-9]{64}$/;

/** Retry an inconclusive probe once. A verified mismatch is final on either attempt. */
export async function checkDockerLaunchIdentity(
  selection: Parameters<typeof readDockerDaemonIdentity>[0],
  expected?: { readonly fingerprint: string; readonly launchId: string }
): Promise<
  | AdmittedDockerDaemon
  | {
      readonly kind: "refused";
      readonly reason: "probe-failed" | "mismatch";
      readonly message: string;
    }
> {
  let daemon = await readDockerDaemonIdentity(selection);
  if (
    daemon.kind === "unverified" ||
    (expected && daemon.kind === "unsupported")
  ) {
    daemon = await readDockerDaemonIdentity(selection);
  }
  if (
    daemon.kind === "unverified" ||
    (expected && daemon.kind === "unsupported")
  ) {
    const reason =
      daemon.kind === "unsupported" ? "no daemon ID" : daemon.reason;
    const phase = expected ? "" : " before starting this copy";
    return {
      kind: "refused",
      reason: "probe-failed",
      message: `Could not verify the Docker daemon${phase} after two attempts (timeout ${DOCKER_DAEMON_ID_TIMEOUT_MS} ms per attempt, last result: ${reason}). Run \`docker info --format '{{.ID}}'\` with the same Docker settings, then retry the original command.`,
    };
  }
  if (expected && daemon.kind === "verified") {
    const observed = dockerDaemonIdentityFingerprint(
      daemon.id,
      expected.launchId
    );
    if (observed !== expected.fingerprint) {
      const recorded = FINGERPRINT.test(expected.fingerprint)
        ? expected.fingerprint
        : "invalid fingerprint";
      return {
        kind: "refused",
        reason: "mismatch",
        message: `This copy is using a different Docker daemon (recorded fingerprint: ${recorded}, observed fingerprint: ${observed}). Restore the original Docker daemon before retrying.`,
      };
    }
  }
  return daemon;
}

export async function assertDockerLaunchEngine(opts: {
  readonly record: ProjectRuntimeStateEntry | null;
  readonly projectDir: string;
  readonly cwd?: string;
  readonly env: Readonly<Record<string, string>>;
  readonly settingsOnly?: boolean;
  readonly captureIdentity?: boolean;
  readonly executeDocker?: typeof exec;
}): Promise<AdmittedDockerDaemon | undefined> {
  const { record } = opts;
  const dockerCwd = opts.cwd ?? opts.projectDir;
  if (
    record?.dockerEngineSelection &&
    record.launchId &&
    record.dockerEngineSelection !==
      (await dockerEngineSelectionFingerprint({
        env: opts.env,
        cwd: dockerCwd,
        launchId: record.launchId,
      }))
  ) {
    throw new CliUsageError(
      "This copy was started with different Docker connection settings. Restore those settings before changing the running copy."
    );
  }
  if (opts.settingsOnly) {
    return undefined;
  }
  if (record?.dockerDaemonIdentityState === "unverified") {
    throw new CliUsageError(
      "The Docker daemon could not be verified when this copy started."
    );
  }
  if (!(opts.captureIdentity || record?.dockerDaemonIdentity)) {
    return undefined;
  }
  const selection = {
    cwd: dockerCwd,
    env: opts.env,
    executeDocker: opts.executeDocker,
  };
  const daemon = await checkDockerLaunchIdentity(
    selection,
    record?.dockerDaemonIdentity && record.launchId
      ? { fingerprint: record.dockerDaemonIdentity, launchId: record.launchId }
      : undefined
  );
  if (daemon.kind === "refused") {
    throw new CliUsageError(daemon.message);
  }
  return daemon;
}
