import { constants } from "node:fs";
import { access, lstat, stat } from "node:fs/promises";
import { dirname, join } from "node:path";
import { isRecord } from "./guards.ts";
import { LIFECYCLE_SUPERVISOR_VERSION } from "./lifecycle-supervisor-handshake.ts";
import { readBoundedStream } from "./shell.ts";

/** Companion executables shipped beside `hack` in v5 standalone release archives. */
export const INSTALL_COMPANION_NAMES = [
  "hack-config-compiler",
  "hack-lifecycle-supervisor",
] as const;

export type InstallCompanionName = (typeof INSTALL_COMPANION_NAMES)[number];

export type CompanionStatus = "ok" | "missing" | "incompatible" | "untrusted";

export type CompanionInspection = {
  readonly name: InstallCompanionName;
  readonly path: string;
  readonly status: CompanionStatus;
  readonly reason: string | null;
};

export type InstallCompanionsReport = {
  readonly binaryPath: string;
  readonly ok: boolean;
  readonly companions: readonly CompanionInspection[];
  readonly problems: readonly CompanionInspection[];
};

const DEFAULT_HANDSHAKE_TIMEOUT_MS = 5000;
const MAX_HANDSHAKE_OUTPUT_BYTES = 64 * 1024;

/**
 * Validate the minimal v1 JSON protocol reply from `hack-config-compiler --protocol`.
 * Pure parser shared by pre-publication staging and post-install inspection.
 */
export function isValidConfigCompilerProtocol(stdout: string): boolean {
  let parsed: unknown;
  try {
    parsed = JSON.parse(stdout);
  } catch {
    return false;
  }
  return (
    isRecord(parsed) &&
    parsed.transport_version === 1 &&
    parsed.authored_version === 1 &&
    parsed.plan_version === 1
  );
}

/**
 * Decide whether a companion file's UID is trusted for `binaryPath`.
 *
 * Accepts:
 * - the current user (`currentUid`);
 * - `root` (`uid === 0`, e.g. devcontainer `/usr/local/bin` installs run as a non-root user);
 * - the owner of `binaryPath` itself (e.g. shared Linuxbrew prefixes owned by `linuxbrew`),
 *   since any account able to replace companions in that prefix can already replace `hack`.
 */
export function isTrustedCompanionOwner(opts: {
  readonly companionUid: number;
  readonly currentUid: number | undefined;
  readonly binaryOwnerUid: number | undefined;
}): boolean {
  if (opts.currentUid === undefined) {
    return true;
  }
  return (
    opts.companionUid === opts.currentUid ||
    opts.companionUid === 0 ||
    (opts.binaryOwnerUid !== undefined &&
      opts.companionUid === opts.binaryOwnerUid)
  );
}

/**
 * Inspect only the companion executables immediately beside `binaryPath`.
 *
 * Fail-closed security invariants:
 * - Never searches `PATH` or falls back to any other directory.
 * - Uses `lstat` on each companion and refuses symlinks, non-regular files,
 *   foreign-owned files (not current user, root, or owner of `binaryPath`), or
 *   group/world-writable files without executing them.
 * - Intentionally does not fail solely because `dirname(binaryPath)` is group-writable
 *   (e.g. `/usr/local/bin` with `admin` 0775 on older macOS setups), because any account
 *   able to swap entries in that directory can already replace `binaryPath` itself.
 * - Executes handshakes with an empty environment (`env: {}`) and bounded time/output.
 */
export async function inspectInstallCompanions(opts: {
  readonly binaryPath: string;
  readonly timeoutMs?: number;
}): Promise<InstallCompanionsReport> {
  const binDir = dirname(opts.binaryPath);
  const timeoutMs = opts.timeoutMs ?? DEFAULT_HANDSHAKE_TIMEOUT_MS;
  const binaryOwnerUid = await stat(opts.binaryPath)
    .then((info) => info.uid)
    .catch(() => undefined);
  const companions = await Promise.all(
    INSTALL_COMPANION_NAMES.map((name) =>
      inspectCompanion({
        name,
        path: join(binDir, name),
        binaryOwnerUid,
        timeoutMs,
      })
    )
  );
  const problems = companions.filter((entry) => entry.status !== "ok");
  return {
    binaryPath: opts.binaryPath,
    ok: problems.length === 0,
    companions,
    problems,
  };
}

async function inspectCompanion(opts: {
  readonly name: InstallCompanionName;
  readonly path: string;
  readonly binaryOwnerUid: number | undefined;
  readonly timeoutMs: number;
}): Promise<CompanionInspection> {
  let info: Awaited<ReturnType<typeof lstat>>;
  try {
    info = await lstat(opts.path);
  } catch (error: unknown) {
    const code =
      typeof error === "object" && error !== null && "code" in error
        ? (error as { code?: unknown }).code
        : undefined;
    if (code === "ENOENT") {
      return {
        name: opts.name,
        path: opts.path,
        status: "missing",
        reason: "missing beside hack",
      };
    }
    return {
      name: opts.name,
      path: opts.path,
      status: "untrusted",
      reason: "cannot be inspected safely",
    };
  }

  if (!info.isFile() || info.isSymbolicLink()) {
    return {
      name: opts.name,
      path: opts.path,
      status: "untrusted",
      reason: "must be a regular file beside hack (symlinks are refused)",
    };
  }

  if (
    !isTrustedCompanionOwner({
      companionUid: info.uid,
      currentUid: process.getuid?.(),
      binaryOwnerUid: opts.binaryOwnerUid,
    })
  ) {
    return {
      name: opts.name,
      path: opts.path,
      status: "untrusted",
      reason: "not owned by the current user, root, or the hack binary owner",
    };
  }

  if ((info.mode & 0o022) !== 0) {
    return {
      name: opts.name,
      path: opts.path,
      status: "untrusted",
      reason: "writable by group or other users",
    };
  }

  const executable = await access(opts.path, constants.X_OK).then(
    () => true,
    () => false
  );
  if (!executable) {
    return {
      name: opts.name,
      path: opts.path,
      status: "incompatible",
      reason: "not executable",
    };
  }

  const arg = opts.name === "hack-config-compiler" ? "--protocol" : "--version";
  const output = await runBoundedHandshake({
    path: opts.path,
    arg,
    timeoutMs: opts.timeoutMs,
  });
  if (output === null) {
    return {
      name: opts.name,
      path: opts.path,
      status: "incompatible",
      reason: "handshake failed or timed out",
    };
  }

  const matches =
    opts.name === "hack-config-compiler"
      ? isValidConfigCompilerProtocol(output)
      : output.trim() === LIFECYCLE_SUPERVISOR_VERSION;

  if (!matches) {
    return {
      name: opts.name,
      path: opts.path,
      status: "incompatible",
      reason: "handshake does not match this CLI",
    };
  }

  return {
    name: opts.name,
    path: opts.path,
    status: "ok",
    reason: null,
  };
}

async function runBoundedHandshake(opts: {
  readonly path: string;
  readonly arg: string;
  readonly timeoutMs: number;
}): Promise<string | null> {
  let child: Bun.Subprocess<"ignore", "pipe", "ignore">;
  try {
    child = Bun.spawn([opts.path, opts.arg], {
      env: {},
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
    });
  } catch {
    return null;
  }

  const io = new AbortController();
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    io.abort();
    try {
      child.kill("SIGKILL");
    } catch {
      // Child may have already exited.
    }
  }, opts.timeoutMs);

  try {
    const [code, bytes] = await Promise.all([
      child.exited,
      readBoundedStream(
        child.stdout,
        MAX_HANDSHAKE_OUTPUT_BYTES,
        io.signal,
        () => {
          throw new Error("Handshake output exceeded budget.");
        }
      ),
    ]);
    if (timedOut || code !== 0) {
      return null;
    }
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes);
  } catch {
    try {
      child.kill("SIGKILL");
    } catch {
      // Child may have already exited.
    }
    await child.exited.catch(() => undefined);
    return null;
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Actionable, install-kind-specific repair guidance when required companions
 * are missing, incompatible, or untrusted (for example after updating from
 * published v4.3.0 or v4.3.1, whose updater copied `hack`, `assets/`, and
 * `binaries/` only).
 */
export function formatCompanionRepairGuidance(opts: {
  readonly installKind: "standalone" | "homebrew" | "symlink" | "dev-wrapper";
  readonly problems: readonly CompanionInspection[];
  readonly command?: string;
}): string {
  const details = opts.problems
    .map((problem) =>
      problem.reason ? `${problem.name} (${problem.reason})` : problem.name
    )
    .join(", ");
  const cli = opts.command ?? "hack";
  if (opts.installKind === "homebrew") {
    return `Required companion binaries are missing or incompatible: ${details}. Reinstall via Homebrew: brew update && brew reinstall hack-dance/tap/hack`;
  }
  if (opts.installKind === "dev-wrapper") {
    return `Required companion binaries are missing or incompatible: ${details}. Rebuild them from the repo (bun run build:config-compiler && bun run build:lifecycle-supervisor) or install a release build with hack-install.sh.`;
  }
  if (opts.installKind === "symlink") {
    return `Required companion binaries are missing or incompatible: ${details}. Reinstall from a verified release archive with hack-install.sh.`;
  }
  const untrusted = opts.problems.filter(
    (problem) => problem.status === "untrusted"
  );
  if (untrusted.length > 0) {
    const paths = untrusted.map((problem) => problem.path).join(", ");
    return `Required companion binaries cannot be trusted: ${details}. Remove or fix the untrusted path(s) (${paths}) first, then run \`${cli} update --repair\` or reinstall with hack-install.sh.`;
  }
  return `Required companion binaries are missing or incompatible: ${details}. Published v4.3.0/v4.3.1 updaters copy hack, assets/, and binaries/ only. Run \`${cli} update --repair\` to reinstall verified release binaries and assets, or reinstall with hack-install.sh.`;
}
