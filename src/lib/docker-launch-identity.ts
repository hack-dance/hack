import {
  DOCKER_DAEMON_ID_TIMEOUT_MS,
  type DockerDaemonObservation,
  dockerDaemonIdentityFingerprint,
  readDockerDaemonIdentity,
} from "./docker-helper-environment.ts";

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
  AdmittedDockerDaemon | { readonly kind: "refused"; readonly message: string }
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
        message: `This copy is using a different Docker daemon (recorded fingerprint: ${recorded}, observed fingerprint: ${observed}). Restore the original Docker daemon before retrying.`,
      };
    }
  }
  return daemon;
}
