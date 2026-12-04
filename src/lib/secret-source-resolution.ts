/**
 * What a command needs to turn stored external references into values: the
 * directories a provider program must not come from, ownership of the
 * process signals while a provider runs, and one closed error.
 *
 * The provider code in `secret-sources.ts` listens for no process signal and
 * knows nothing about projects. This module is the only place that joins it
 * to a command.
 */
import { readdir, realpath, stat } from "node:fs/promises";
import { basename, dirname, join, resolve } from "node:path";
import { HackCliError } from "./cli-result.ts";
import { isRecord } from "./guards.ts";
import {
  createSecretSourceSession,
  type SecretSourceSessionFailure,
} from "./secret-sources.ts";

export type ExternalEnvReference = {
  readonly key: string;
  readonly provider: string;
  readonly reference: string;
};

/** Why a command could not get a value; the provider's codes and one of ours. */
export type ExternalEnvFailure =
  | SecretSourceSessionFailure["code"]
  | "repository_unknown";

const FAILURE_TEXT: Readonly<Record<ExternalEnvFailure, string>> = {
  repository_unknown:
    "Hack could not read the layout of the git repository this project is in, so it cannot rule out a provider program that the repository supplies. No provider program was run",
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
  readonly failure: ExternalEnvFailure;

  constructor(opts: {
    readonly keys: readonly string[];
    readonly provider: string;
    readonly failure: ExternalEnvFailure;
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

const GIT_ENTRY = ".git";
const GIT_FILE_PREFIX = "gitdir: ";
/** Larger than any path a git pointer file holds. */
const GIT_POINTER_LIMIT_BYTES = 16 * 1024;

function isMissing(error: unknown): boolean {
  return (
    isRecord(error) && (error.code === "ENOENT" || error.code === "ENOTDIR")
  );
}

/**
 * The path a git pointer file holds: its text without the one line feed git
 * ends it with. Nothing else is removed, because a directory name may end in
 * a space. `null` when the file is not there.
 */
async function readGitPointer(path: string): Promise<string | null> {
  let text: string;
  try {
    const file = Bun.file(path);
    if (file.size > GIT_POINTER_LIMIT_BYTES) {
      throw new Error("git pointer file too large");
    }
    text = await file.text();
  } catch (error: unknown) {
    if (isMissing(error)) {
      return null;
    }
    throw error;
  }
  return text.endsWith("\n") ? text.slice(0, -1) : text;
}

/** The git directory of the checkout whose `.git` entry is in `directory`. */
async function gitDirectoryAt(directory: string): Promise<string | null> {
  const entry = join(directory, GIT_ENTRY);
  let kind: Awaited<ReturnType<typeof stat>>;
  try {
    kind = await stat(entry);
  } catch (error: unknown) {
    if (isMissing(error)) {
      return null;
    }
    throw error;
  }
  if (kind.isDirectory()) {
    return await realpath(entry);
  }
  const pointer = await readGitPointer(entry);
  if (!pointer?.startsWith(GIT_FILE_PREFIX)) {
    throw new Error("unreadable git pointer file");
  }
  return await realpath(
    resolve(directory, pointer.slice(GIT_FILE_PREFIX.length))
  );
}

/**
 * The canonical directories a provider program must not live in: the project,
 * the checkout it is in, and every other checkout of the same repository (the
 * main one and each linked worktree).
 *
 * This is read from the repository's own files, not by running `git`: the
 * answer decides which program may read the user's vault, and a `git` found
 * on `PATH` is a program a repository could supply. It returns `unknown`
 * when a repository is there but its layout cannot be read, and the caller
 * then refuses. Only a project with no `.git` entry in it or above it counts
 * as outside any repository. A separate clone of the same repository
 * elsewhere on disk is not part of this.
 */
export async function secretSourceForbiddenRoots(opts: {
  readonly projectRoot: string;
}): Promise<readonly string[] | "unknown"> {
  try {
    const project = await realpath(opts.projectRoot);
    const roots = new Set<string>([opts.projectRoot, project]);
    let checkout: string | null = null;
    let gitDirectory: string | null = null;
    for (let directory = project; ; directory = dirname(directory)) {
      gitDirectory = await gitDirectoryAt(directory);
      if (gitDirectory !== null) {
        checkout = directory;
        break;
      }
      if (dirname(directory) === directory) {
        break;
      }
    }
    if (checkout === null || gitDirectory === null) {
      return [...roots];
    }
    roots.add(checkout);
    // A linked worktree's git directory names the shared one in `commondir`.
    const common = await readGitPointer(join(gitDirectory, "commondir"));
    const commonDirectory =
      common === null
        ? gitDirectory
        : await realpath(resolve(gitDirectory, common));
    if (basename(commonDirectory) === GIT_ENTRY) {
      roots.add(dirname(commonDirectory));
    }
    for (const worktree of await linkedWorktreeRoots(commonDirectory)) {
      roots.add(worktree);
    }
    return [...roots];
  } catch {
    return "unknown";
  }
}

/**
 * The linked worktrees a repository records, each as written and, when it
 * still exists, as its canonical path. Throws when an entry cannot be read.
 */
async function linkedWorktreeRoots(commonDirectory: string): Promise<string[]> {
  const registry = join(commonDirectory, "worktrees");
  let names: string[] = [];
  try {
    names = await readdir(registry);
  } catch (error: unknown) {
    if (!isMissing(error)) {
      throw error;
    }
  }
  const roots: string[] = [];
  for (const name of names) {
    // Each entry records where that worktree's `.git` file is.
    const pointer = await readGitPointer(join(registry, name, "gitdir"));
    if (pointer === null || pointer === "") {
      throw new Error("unreadable worktree entry");
    }
    const worktree = dirname(resolve(join(registry, name), pointer));
    roots.push(worktree);
    try {
      roots.push(await realpath(worktree));
    } catch (error: unknown) {
      // A worktree that was removed without `git worktree prune` holds no
      // program; anything else is not known.
      if (!isMissing(error)) {
        throw error;
      }
    }
  }
  return roots;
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
  if (forbiddenRoots === "unknown") {
    throw new ProjectEnvSourceFailedError({
      keys: opts.references.map((entry) => entry.key),
      provider: opts.references[0]?.provider ?? "",
      failure: "repository_unknown",
    });
  }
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
