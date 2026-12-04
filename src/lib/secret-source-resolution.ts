/**
 * What a command needs to turn stored external references into values: the
 * directories a provider program must not come from, ownership of the
 * process signals while a provider runs, and one closed error.
 *
 * The provider code in `secret-sources.ts` listens for no process signal and
 * knows nothing about projects. This module is the only place that joins it
 * to a command.
 */
import { realpath } from "node:fs/promises";
import { HackCliError } from "./cli-result.ts";
import { listGitWorktrees } from "./git-worktree.ts";
import {
  createSecretSourceSession,
  type SecretSourceSessionFailure,
} from "./secret-sources.ts";

export type ExternalEnvReference = {
  readonly key: string;
  readonly provider: string;
  readonly reference: string;
};

const FAILURE_TEXT: Readonly<
  Record<SecretSourceSessionFailure["code"], string>
> = {
  not_installed:
    "its program was not found. For 1Password, install the `op` command line tool, or set HACK_OP_PATH to its absolute path",
  timeout:
    "it did not answer in time. If it is waiting for an approval or a sign-in, give that and run the command again",
  too_large: "the value it returned is larger than 64 KiB",
  malformed_output: "the value it returned is not text Hack can pass on",
  failed:
    "it did not return the value. Check that you are signed in, that the item exists and that you may read it. A provider program inside this project or its repository is never run",
  unknown_provider: "this version of Hack has no provider with that name",
  too_many: "one command can resolve at most 64 different references",
};

/**
 * A provider could not supply a value. The message names the variable, the
 * provider and a fixed reason. It never holds the reference, which can name
 * a vault or an item, or anything the provider printed.
 */
export class ProjectEnvSourceFailedError extends HackCliError {
  readonly failure: SecretSourceSessionFailure["code"];

  constructor(opts: {
    readonly keys: readonly string[];
    readonly provider: string;
    readonly failure: SecretSourceSessionFailure["code"];
  }) {
    const names = [...opts.keys].sort((left, right) =>
      left.localeCompare(right)
    );
    super({
      code: "E_ENV_SOURCE_UNAVAILABLE",
      message: `Could not get ${names.join(", ")} from the external secret source "${opts.provider}": ${FAILURE_TEXT[opts.failure]}. No value was handed to any process.`,
      detail: { reason: opts.failure, provider: opts.provider, keys: names },
    });
    this.name = "ProjectEnvSourceFailedError";
    this.failure = opts.failure;
  }
}

/**
 * The canonical directories a provider program must not live in: the project
 * and every checkout of its repository. When the project is not a git
 * checkout, or git cannot list its checkouts, that is the project alone.
 */
export async function secretSourceForbiddenRoots(opts: {
  readonly projectRoot: string;
}): Promise<readonly string[]> {
  const candidates = [
    opts.projectRoot,
    ...((
      await listGitWorktrees({ repoRoot: opts.projectRoot, timeoutMs: 5000 })
    )
      ?.map((entry) => entry.path)
      .filter((path) => path !== "") ?? []),
  ];
  const roots = new Set<string>();
  for (const candidate of candidates) {
    roots.add(candidate);
    try {
      roots.add(await realpath(candidate));
    } catch {
      // A checkout that is listed but gone holds no program.
    }
  }
  return [...roots];
}

/**
 * Resolve these references for one command and return each variable's value.
 *
 * While providers run, this owns SIGINT and SIGTERM: a signal stops the
 * provider program, waits for it to be gone, and is then delivered to this
 * process again with the listeners removed, so the command ends the way the
 * signal would have ended it. Values are returned to the caller and held
 * nowhere else; the session is ended before this returns.
 */
export async function resolveExternalEnvReferences(opts: {
  readonly projectRoot: string;
  readonly references: readonly ExternalEnvReference[];
  readonly env?: Readonly<Record<string, string | undefined>>;
}): Promise<ReadonlyMap<string, string>> {
  if (opts.references.length === 0) {
    return new Map();
  }
  const forbiddenRoots = await secretSourceForbiddenRoots(opts);
  const cancel = new AbortController();
  let received: "SIGINT" | "SIGTERM" | undefined;
  const onInterrupt = (): void => {
    received ??= "SIGINT";
    cancel.abort();
  };
  const onTerminate = (): void => {
    received ??= "SIGTERM";
    cancel.abort();
  };
  process.on("SIGINT", onInterrupt);
  process.on("SIGTERM", onTerminate);
  const session = createSecretSourceSession({
    forbiddenRoots,
    signal: cancel.signal,
    env: opts.env,
  });
  try {
    const result = await session.resolve(
      opts.references.map((entry) => entry.reference)
    );
    if (received !== undefined) {
      // Cleanup is done. End the way the signal would have.
      process.removeListener("SIGINT", onInterrupt);
      process.removeListener("SIGTERM", onTerminate);
      process.kill(process.pid, received);
      // The signal ends the process, or another listener of the command
      // takes it from here. Give it a moment before treating the command as
      // still running; then it is an ordinary refusal.
      await Bun.sleep(1000);
      throw new ProjectEnvSourceFailedError({
        keys: opts.references.map((entry) => entry.key),
        provider: opts.references[0]?.provider ?? "",
        failure: "failed",
      });
    }
    if (!result.ok) {
      const failed = opts.references.filter(
        (entry) => entry.reference === result.failure.reference
      );
      const named = failed.length > 0 ? failed : opts.references;
      throw new ProjectEnvSourceFailedError({
        keys: named.map((entry) => entry.key),
        provider: named[0]?.provider ?? "",
        failure: result.failure.code,
      });
    }
    return new Map(
      opts.references.map((entry) => [
        entry.key,
        result.values.get(entry.reference) ?? "",
      ])
    );
  } finally {
    session.end();
    process.removeListener("SIGINT", onInterrupt);
    process.removeListener("SIGTERM", onTerminate);
  }
}
