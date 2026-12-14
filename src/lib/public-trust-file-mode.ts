import { constants } from "node:fs";
import { lstat, open } from "node:fs/promises";

/**
 * Mode of the public trust files Hack mounts into project containers.
 *
 * Hack bind-mounts its exported local CA, its combined trust bundle and the
 * optional host CA bundle read-only into every service. Docker mounts a
 * single file by its inode, so the file itself must be readable by others:
 * a service that runs as a non-root user is not the user who wrote it.
 *
 * Two writers leave such a file owner-only. `docker cp` keeps the mode the
 * file has inside the Caddy container (0600 for `root.crt`), and a file
 * created under a strict umask (077) is 0600 whatever mode was asked for.
 * The container user then gets "permission denied" on the mounted file and
 * HTTPS to `*.hack` names fails inside that service.
 *
 * Like `global-container-config.ts`, Hack widens a mode only for content it
 * knows: here, a regular file that holds PEM certificates and no other PEM
 * object. Certificates are public; a private key next to them is never made
 * readable.
 */
export const PUBLIC_TRUST_FILE_MODE = 0o644;

/** Owner, group and others can read: all a mount into a container needs. */
const READABLE_BY_ALL = 0o444;

/** Larger than any real trust store; bounds what one check reads. */
const MAX_TRUST_FILE_BYTES = 8 * 1024 * 1024;
const PEM_CERTIFICATE =
  /-----BEGIN CERTIFICATE-----[A-Za-z0-9+/=\s]+?-----END CERTIFICATE-----/g;
const PEM_OBJECT_START = /-----BEGIN [^-]+-----/;

/**
 * - `readable`: group and others could already read it; nothing changed.
 * - `widened`: it held only certificates and is now 0644.
 * - `left`: missing, a link, not a regular file, not only certificates, or
 *   not this user's to change. Its mode was not touched.
 */
export type PublicTrustFileModeResult = "readable" | "widened" | "left";

/** True when `text` holds at least one certificate and no other PEM object. */
function holdsOnlyCertificates(text: string): boolean {
  const certificates = text.match(PEM_CERTIFICATE);
  if (certificates === null) {
    return false;
  }
  return !PEM_OBJECT_START.test(text.replace(PEM_CERTIFICATE, ""));
}

/**
 * Makes a public trust file readable by a container's non-root user.
 *
 * Never throws and never follows a link at the last component: a link is the
 * user's own arrangement. The content check and the mode change go through
 * one descriptor, so a path swapped in between cannot redirect the change.
 * Only the file's mode changes; its content, owner and directory do not.
 */
export async function ensurePublicTrustFileReadable(
  path: string
): Promise<PublicTrustFileModeResult> {
  const before = await lstat(path).catch(() => null);
  if (before === null || !before.isFile()) {
    return "left";
  }
  if ((before.mode & READABLE_BY_ALL) === READABLE_BY_ALL) {
    return "readable";
  }
  const handle = await open(
    path,
    constants.O_RDONLY | constants.O_NOFOLLOW
  ).catch(() => null);
  if (handle === null) {
    return "left";
  }
  try {
    const info = await handle.stat();
    if (!info.isFile() || info.size > MAX_TRUST_FILE_BYTES) {
      return "left";
    }
    if ((info.mode & READABLE_BY_ALL) === READABLE_BY_ALL) {
      return "readable";
    }
    if (!holdsOnlyCertificates(await handle.readFile("utf8"))) {
      return "left";
    }
    await handle.chmod(PUBLIC_TRUST_FILE_MODE);
    return "widened";
  } catch {
    return "left";
  } finally {
    await handle.close().catch(() => undefined);
  }
}
