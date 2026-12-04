/**
 * What a command needs to turn stored external references into values: the
 * directories a provider program must not come from, ownership of the
 * process signals while a provider runs, and one closed error.
 *
 * The provider code in `secret-sources.ts` listens for no process signal and
 * knows nothing about projects. This module is the only place that joins it
 * to a command.
 */
import { lstat, readdir, realpath, stat } from "node:fs/promises";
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

/**
 * Only "no such entry". A path that runs through something that is not a
 * directory is a broken layout, not an absent file.
 */
function isMissing(error: unknown): boolean {
  return isRecord(error) && error.code === "ENOENT";
}

async function assertDirectory(path: string): Promise<void> {
  if (!(await stat(path)).isDirectory()) {
    throw new Error("not a directory");
  }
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

const GIT_CONFIG_LIMIT_BYTES = 1024 * 1024;
const GIT_CONFIG_SECTION = /^\[\s*([A-Za-z0-9.-]+)(?:\s+"[^"]*")?\s*\]$/;
const GIT_CONFIG_ENTRY = /^([A-Za-z][A-Za-z0-9-]*)\s*=\s*(.*)$/;
const GIT_CONFIG_TRUE = new Set(["true", "yes", "on", "1"]);

/**
 * Where a repository's main checkout is, when its shared git directory is
 * not a `.git` directory inside that checkout: `core.worktree` from the
 * repository's own config file, or `null` for a bare repository, which has
 * none. Throws when the config does not say, or says it in a form this small
 * reader does not take (quoting, escapes, an include): an unknown main
 * checkout must stop resolution, not be assumed away.
 */
async function mainCheckoutFromConfig(
  commonDirectory: string
): Promise<string | null> {
  const file = Bun.file(join(commonDirectory, "config"));
  if (file.size > GIT_CONFIG_LIMIT_BYTES) {
    throw new Error("git config too large");
  }
  const core = gitConfigCoreEntries(await file.text());
  const worktree = core.get("worktree");
  if (worktree !== undefined) {
    if (worktree === "" || worktree.includes('"') || worktree.includes("\\")) {
      throw new Error("git config not understood");
    }
    return resolve(commonDirectory, worktree);
  }
  if (GIT_CONFIG_TRUE.has((core.get("bare") ?? "").toLowerCase())) {
    return null;
  }
  throw new Error("main checkout not recorded");
}

/**
 * The entries of the `[core]` section of a git config file, names in lower
 * case, the last one of each name winning as it does for git. Throws on a
 * section header it cannot read and on any include, because either could
 * hold the entries that matter.
 */
function gitConfigCoreEntries(text: string): Map<string, string> {
  const entries = new Map<string, string>();
  let section = "";
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (line === "" || line.startsWith("#") || line.startsWith(";")) {
      continue;
    }
    if (line.startsWith("[")) {
      section = GIT_CONFIG_SECTION.exec(line)?.[1]?.toLowerCase() ?? "";
      if (section === "" || section.startsWith("include")) {
        throw new Error("git config not understood");
      }
      continue;
    }
    const entry = GIT_CONFIG_ENTRY.exec(line);
    if (section === "core" && entry?.[1] !== undefined) {
      entries.set(entry[1].toLowerCase(), entry[2] ?? "");
    }
  }
  return entries;
}

/**
 * Every checkout of the repository whose `.git` entry is in `directory`: that
 * directory, the repository's main checkout and each linked worktree. `null`
 * when `directory` has no `.git` entry. Throws when it has one that cannot be
 * followed all the way.
 *
 * Paths are followed as written as well as canonically. A `.git` that is a
 * link to a directory stored elsewhere still names its checkout by where the
 * link is, and that is the name the other checkouts' pointer files use.
 */
async function checkoutFamilyAt(directory: string): Promise<string[] | null> {
  const entry = join(directory, GIT_ENTRY);
  try {
    // Presence is judged without following a link: a link to nowhere is a
    // broken repository, not the absence of one.
    await lstat(entry);
  } catch (error: unknown) {
    if (isMissing(error)) {
      return null;
    }
    throw error;
  }
  let gitDirectory = entry;
  if ((await stat(entry)).isFile()) {
    const pointer = await readGitPointer(entry);
    if (!pointer?.startsWith(GIT_FILE_PREFIX)) {
      throw new Error("unreadable git pointer file");
    }
    gitDirectory = resolve(directory, pointer.slice(GIT_FILE_PREFIX.length));
  }
  await assertDirectory(gitDirectory);
  // A linked worktree's git directory names the shared one in `commondir`.
  const common = await readGitPointer(join(gitDirectory, "commondir"));
  const commonDirectory =
    common === null ? gitDirectory : resolve(gitDirectory, common);
  await assertDirectory(commonDirectory);
  const canonicalCommon = await realpath(commonDirectory);

  const roots = [directory];
  const insideCheckout = [commonDirectory, canonicalCommon].filter(
    (path) => basename(path) === GIT_ENTRY
  );
  if (insideCheckout.length > 0) {
    roots.push(...insideCheckout.map((path) => dirname(path)));
  } else if (common !== null) {
    // A linked worktree of a repository whose git directory is not inside
    // its main checkout: only the repository's config can say where that
    // checkout is. (With no `commondir`, `directory` is itself the main
    // checkout or a submodule's, and is already in the list.)
    const main = await mainCheckoutFromConfig(canonicalCommon);
    if (main !== null) {
      roots.push(main);
    }
  }
  roots.push(...(await linkedWorktreeRoots(canonicalCommon)));
  return roots;
}

/**
 * The directories a provider program must not live in: the project, and
 * every checkout of every repository the project is inside. That is each
 * checkout found going up from the project (a submodule or nested repository
 * does not hide the one around it), each one's main checkout, and each one's
 * linked worktrees. Every directory is given as written and canonically.
 *
 * This is read from the repositories' own files, not by running `git`: the
 * answer decides which program may read the user's vault, and a `git` found
 * on `PATH` is a program a repository could supply. It returns `unknown`
 * when a repository is there but its layout cannot be followed all the way,
 * and the caller then refuses. Only a project with no `.git` entry in it or
 * anywhere above it counts as outside any repository. A separate clone of the
 * same repository elsewhere on disk is not part of this.
 */
export async function secretSourceForbiddenRoots(opts: {
  readonly projectRoot: string;
}): Promise<readonly string[] | "unknown"> {
  try {
    const project = await realpath(opts.projectRoot);
    const found = new Set<string>([opts.projectRoot, project]);
    for (let directory = project; ; directory = dirname(directory)) {
      for (const root of (await checkoutFamilyAt(directory)) ?? []) {
        found.add(root);
      }
      if (dirname(directory) === directory) {
        break;
      }
    }
    const roots = new Set<string>(found);
    for (const root of found) {
      try {
        roots.add(await realpath(root));
      } catch (error: unknown) {
        // A checkout that is recorded but gone holds no program.
        if (!isMissing(error)) {
          throw error;
        }
      }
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
    // A worktree that was removed without `git worktree prune` is still
    // listed; the caller drops what no longer exists.
    roots.push(dirname(resolve(join(registry, name), pointer)));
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
