import { isValidConfigCompilerProtocol } from "./install-companions.ts";
import { LIFECYCLE_SUPERVISOR_HANDSHAKE_ARGUMENT } from "./lifecycle-supervisor-handshake.ts";
import { execOrThrow, readBoundedStream } from "./shell.ts";

const HANDSHAKE_PATTERN =
  /^hack-lifecycle-supervisor \S+ protocol=\d+ incremental=\d+$/;
const HANDSHAKE_TIMEOUT_MS = 10_000;
const MAX_HANDSHAKE_OUTPUT_BYTES = 64 * 1024;

/** Execute only a checksum-verified staged CLI and require its documented output. */
export async function verifyStagedReleaseVersion(
  binary: string,
  version: string
): Promise<void> {
  const result = await execOrThrow([binary, "--version"], {
    stdin: "ignore",
    timeoutMs: HANDSHAKE_TIMEOUT_MS,
  });
  if (result.stdout.trim() !== `hack v${version}`) {
    throw new Error(
      "Downloaded CLI version does not match the selected release; installation unchanged."
    );
  }
}

async function outputOf(command: readonly string[]): Promise<string | null> {
  let child: Bun.Subprocess<"ignore", "pipe", "ignore">;
  try {
    child = Bun.spawn([...command], {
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
  }, HANDSHAKE_TIMEOUT_MS);

  try {
    const [code, bytes] = await Promise.all([
      child.exited,
      readBoundedStream(
        child.stdout,
        MAX_HANDSHAKE_OUTPUT_BYTES,
        io.signal,
        () => {
          throw new Error("Staged handshake output exceeded budget.");
        }
      ),
    ]);
    if (timedOut || code !== 0) {
      return null;
    }
    return new TextDecoder("utf-8", { fatal: true }).decode(bytes).trim();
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

async function stagedCliHandshake(cli: string): Promise<string | null> {
  const expected = await outputOf([
    cli,
    LIFECYCLE_SUPERVISOR_HANDSHAKE_ARGUMENT,
  ]);
  return expected !== null && HANDSHAKE_PATTERN.test(expected)
    ? expected
    : null;
}

/**
 * Before publication, probe the staged CLI handshake once and require both
 * companions (`hack-lifecycle-supervisor` and `hack-config-compiler`) to match
 * when the CLI declares the v5 companion handshake. Staged CLIs that do not
 * declare a handshake are legacy releases.
 */
export async function verifyStagedReleaseCompanions(opts: {
  readonly cli: string;
  readonly requireHandshake?: boolean;
  readonly compatibilityCli?: string | null;
  readonly supervisor: string | null;
  readonly compiler: string | null;
}): Promise<void> {
  const expected = await stagedCliHandshake(opts.cli);
  if (expected === null) {
    if (opts.requireHandshake) {
      throw new Error(
        "Rust release CLI did not complete the companion handshake. Installation unchanged."
      );
    }
    return;
  }
  // The Rust CLI now answers directly. Preserve the staged handler check
  // even if both executables report the same public release version.
  if (
    opts.compatibilityCli &&
    (await stagedCliHandshake(opts.compatibilityCli)) !== expected
  ) {
    throw new Error(
      "Compatibility CLI does not match the Rust lifecycle protocol. Installation unchanged."
    );
  }
  const actualSupervisor = opts.supervisor
    ? await outputOf([opts.supervisor, "--version"])
    : null;
  if (actualSupervisor !== expected) {
    throw new Error(
      "Release lifecycle supervisor companion is missing or does not match its CLI; installation unchanged."
    );
  }
  const actualCompiler = opts.compiler
    ? await outputOf([opts.compiler, "--protocol"])
    : null;
  if (
    actualCompiler === null ||
    !isValidConfigCompilerProtocol(actualCompiler)
  ) {
    throw new Error(
      "Release config compiler companion is missing or does not match its CLI; installation unchanged."
    );
  }
}
