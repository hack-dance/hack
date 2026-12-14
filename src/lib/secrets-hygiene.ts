import { constants, type Stats } from "node:fs";
import { lstat, open, readdir, realpath, stat } from "node:fs/promises";
import {
  basename,
  dirname,
  isAbsolute,
  join,
  relative,
  resolve,
  sep,
} from "node:path";
import { PROJECT_ENV_KEY_FILENAME } from "../constants.ts";
import {
  findStaleMuxEnvironments,
  MUX_ENVIRONMENT_TTL_MS,
  removeStaleMuxEnvironment,
  type StaleMuxEnvironment,
} from "../mux/private-environment.ts";
import { childEnvironment } from "./child-environment.ts";
import { composeEnvOverrideAdoptionBound } from "./compose-env-at-rest.ts";
import {
  clearLooseEnvLayerWarningThrottle,
  displayPath,
  MACHINE_LOCAL_LAYER_NAME,
  PLAINTEXT_DOTENV_NAME,
} from "./env-layer-modes.ts";
import { gitignoreLinePattern, writeTextFileAtomicIfChanged } from "./fs.ts";
import { isKeychainDisabled } from "./keychain.ts";
import {
  isLive,
  livePaths,
  muxRemovalTargets,
  realpathOrMissing,
  removalAllowed,
} from "./live-inputs.ts";
import {
  findStagingLeftovers,
  legacyStagingTargetName,
  removeStagingLeftover,
  type StagingLeftover,
} from "./private-staging.ts";
import {
  isGitIgnoredProjectEnvPath,
  isGitTrackedOrUnknownProjectPath,
  isInsideGitCheckoutMarker,
} from "./project-env-config.ts";

/**
 * `hack doctor`'s "secrets hygiene" section (HACK-2165): files at rest that
 * hold env values or keys, for a project and for the global Hack home.
 *
 * It reports loose permission modes, links, tracked or unignored
 * secret-bearing files, staging copies left by interrupted writes, payloads
 * staged for terminal sessions that never ran, and an encrypted store whose
 * key file is missing. Findings name files, never values; nothing is read
 * except directory listings, file metadata and git's answers.
 *
 * Ownership of fixes: `--fix` only tightens modes of this user's regular
 * files, adds missing ignore entries, and removes Hack's own leftovers (by
 * their staging names, old enough, still the file that was found). It never
 * deletes a store, a key or a file a user wrote.
 */

/** What a secret-bearing file holds, for messages. */
type Holds =
  | "machine-local env values"
  | "plaintext env values"
  | "generated env state"
  | "generated Compose env override"
  | "generated Compose override"
  | "the project env key"
  | "an encrypted secret store"
  | "an encrypted store key";

type Candidate = {
  readonly path: string;
  readonly holds: Holds;
  /**
   * When set, loose permissions are still reported, but `--fix` does not
   * `chmod` the file (for example, a saved `hack config adopt` generation
   * pins the file's mode and ctime in its integrity proof).
   */
  readonly modeFixBlockedReason?: string;
  /**
   * Inside a checkout: the ignore file and entry that keep it out of git.
   * Null for files outside any project tree (git common dir, Hack home).
   */
  readonly ignore: {
    readonly projectRoot: string;
    readonly gitignorePath: string;
    readonly entry: string;
    /**
     * The path git is asked about, spelled relative to `projectRoot`, when it
     * differs from the candidate's (a resolved alias); defaults to it.
     */
    readonly gitPath?: string;
    /**
     * Another repository's work tree (not the project's): reported, never
     * repaired, since the hygiene check does not edit other repositories.
     */
    readonly manual?: boolean;
  } | null;
};

export type SecretsHygieneFix =
  | {
      readonly kind: "chmod";
      readonly path: string;
      readonly stats: Stats;
      readonly mode: number;
    }
  | {
      readonly kind: "ignore";
      readonly gitignorePath: string;
      readonly entry: string;
      /** Asked again after the entry is added: the fix counts only if git now ignores it. */
      readonly verify: { readonly projectRoot: string; readonly path: string };
    }
  | {
      readonly kind: "remove_leftover";
      readonly leftover: StagingLeftover;
      /** Resolved again just before removal: a live input is never removed. */
      readonly scope?: SecretsHygieneScope;
    }
  | {
      readonly kind: "remove_mux";
      readonly stale: StaleMuxEnvironment;
      /** As for `remove_leftover`. */
      readonly scope?: SecretsHygieneScope;
    };

/** A directory's identity, captured at inspection and checked before a fix. */
export type DirectoryGuard = {
  readonly path: string;
  readonly dev: number;
  readonly ino: number;
};

export type SecretsHygieneFinding = {
  readonly status: "warn" | "error";
  readonly path: string;
  /** Value-free; names the file and what it holds. */
  readonly message: string;
  readonly fix: SecretsHygieneFix | null;
  /**
   * The directory `fix` changes, as inspected. A fix is skipped when that
   * path no longer names the same directory, so a directory replaced by a
   * link after inspection is never written through.
   */
  readonly guard?: DirectoryGuard;
};

/** One file or directory the inspection covers, labelled for messages. */
export type SecretsHygieneScope = {
  /** Global configuration file read while resolving the current inputs. */
  readonly globalConfigPath?: string;
  /** The project's root and its `.hack` directory, or null for none. */
  readonly project: {
    readonly projectRoot: string;
    readonly projectDir: string;
  } | null;
  /** The shared key in the git common directory, when there is one. */
  readonly sharedKeyPath: string | null;
  /** Configured encrypted-file stores (project and global), de-duplicated. */
  readonly stores: readonly {
    readonly storePath: string;
    readonly keyPath: string;
    /**
     * For paths a project's own configuration chose (it may come from a
     * cloned repository): fixes and leftover sweeps apply only to files
     * whose directory resolves inside one of these roots (the checkout and
     * the Hack home); elsewhere the finding is reported without a fix.
     * Absent for the user's global configuration.
     */
    readonly fixRoots?: readonly string[];
  }[];
  /** Parent of terminal-session payloads; the OS temporary directory. */
  readonly tmpDir?: string;
  /** Whether `HACK_SECRETS_FILE_KEY` supplies the store key. */
  readonly storeKeyFromEnvironment: boolean;
  readonly now?: number;
};

const LOCAL_LAYER = MACHINE_LOCAL_LAYER_NAME;
const PLAINTEXT_DOTENV = PLAINTEXT_DOTENV_NAME;
const HACK_DIR_STAGED =
  /^(\.env(\.[A-Za-z0-9_-]+)?|hack\.env\..*yaml|\.gitignore)$/;

/** Whether a `relative()` result leaves its base (`..` as a path segment). */
function isOutside(rel: string): boolean {
  return rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel);
}

/**
 * Whether `path`'s directory resolves (links followed) inside one of
 * `roots`; with no roots, any path qualifies. A directory that can't be
 * resolved does not.
 */
async function fixAllowed(opts: {
  readonly path: string;
  readonly roots: readonly string[] | undefined;
}): Promise<boolean> {
  if (!opts.roots) {
    return true;
  }
  // Through the nearest existing ancestor, so a store path whose directory
  // does not exist yet is judged by where it will be created.
  const dir = await resolveExisting(dirname(opts.path));
  if (!dir) {
    return false;
  }
  for (const root of opts.roots) {
    const real = await realpath(root).catch(() => null);
    if (real && (dir === real || !isOutside(relative(real, dir)))) {
      return true;
    }
  }
  return false;
}

/**
 * A file or directory name as a literal `.gitignore` pattern: glob and
 * escape characters (`\\ * ? [ ]`) are escaped everywhere, a leading `#` or
 * `!` is escaped so the line is neither a comment nor a negation, and a
 * trailing space is escaped so git keeps it.
 */
export function gitignoreLiteral(name: string): string {
  return name
    .replace(GITIGNORE_GLOB, "\\$&")
    .replace(GITIGNORE_LEADING, "\\$&")
    .replace(GITIGNORE_TRAILING_SPACE, "\\ ");
}

const UNWRITABLE_IGNORE_ENTRY = /[\u0000-\u001f\u007f]/;
const GITIGNORE_GLOB = /[\\*?[\]]/g;
const GITIGNORE_LEADING = /^[#!]/;
const GITIGNORE_TRAILING_SPACE = / $/;

/** POSIX shell single-quoting. */
function shellQuote(text: string): string {
  return `'${text.replaceAll("'", "'\\''")}'`;
}

/**
 * How to untrack a file: a `git rm --cached` command with the name
 * shell-quoted, or, when the name holds characters no command should carry
 * to a terminal, the instruction without a command.
 */
function untrackAdvice(path: string, projectRoot: string): string {
  const rel = relative(projectRoot, path);
  return displayPath(rel) === rel
    ? `untrack it with git --literal-pathspecs rm --cached -- ${shellQuote(rel)} (from the project root)`
    : "untrack it with git rm --cached (its name holds control characters, so no command is printed)";
}

function octal(mode: number): string {
  return (mode & 0o777).toString(8).padStart(4, "0");
}

/** A path for messages: project-relative when inside, never with control characters. */
function shown(path: string, project: SecretsHygieneScope["project"]): string {
  return displayPath(rawShown(path, project));
}

function rawShown(
  path: string,
  project: SecretsHygieneScope["project"]
): string {
  if (!project) {
    return path;
  }
  const rel = relative(project.projectRoot, path);
  return isOutside(rel) ? path : rel;
}

const GENERATED_ENV_STATE_FILE = ".env.state.json";
const GENERATED_COMPOSE_ENV_OVERRIDE =
  /^(?:(?:compose\.env|foreground-env\.[0-9a-f]{64})\.override|compose\.remote\.override\.[^/]+)\.yml$/;
const GENERATED_COMPOSE_OVERRIDE = /^compose(?:\.[^/]+)?\.override\.yml$/;
const ADOPTION_PINNED_INTERNAL_OVERRIDES = new Set([
  "compose.env.override.yml",
  "compose.runtime.override.yml",
]);
const ADOPTION_PINNED_BRANCH_OVERRIDE =
  /^compose\.[^/]+\.runtime\.override\.yml$/;
const ADOPTION_PINNED_MODE_FIX_REASON =
  "a saved 'hack config adopt' generation pins this file's mode and metadata, so automatic mode fixes leave it unchanged until adoption is rolled back";

/** What a file in `.hack` holds, or null when it holds no env values. */
function holdsForProjectFile(name: string): Holds | null {
  if (LOCAL_LAYER.test(name)) {
    return "machine-local env values";
  }
  if (PLAINTEXT_DOTENV.test(name)) {
    return "plaintext env values";
  }
  return null;
}

/** What a generated Compose override file in `.hack/.internal` or `.hack/.branch` holds. */
function holdsForGeneratedComposeOverride(name: string): Holds | null {
  if (GENERATED_COMPOSE_ENV_OVERRIDE.test(name)) {
    return "generated Compose env override";
  }
  if (GENERATED_COMPOSE_OVERRIDE.test(name)) {
    return "generated Compose override";
  }
  return null;
}

/** True when a generated override file's mode/ctime can be pinned by a saved adoption proof. */
function isAdoptionPinnedOverrideName(opts: {
  readonly kind: "internal" | "branch";
  readonly name: string;
}): boolean {
  return opts.kind === "internal"
    ? ADOPTION_PINNED_INTERNAL_OVERRIDES.has(opts.name)
    : ADOPTION_PINNED_BRANCH_OVERRIDE.test(opts.name);
}

/** Lists generated override candidates in a real (non-symlink) subdirectory of `.hack`. */
async function generatedOverrideCandidates(opts: {
  readonly directory: string;
  readonly kind: "internal" | "branch";
  readonly adoptionBound: boolean;
  readonly onReadError?: (failure: {
    readonly path: string;
    readonly error: unknown;
  }) => void;
}): Promise<Candidate[]> {
  let stats: Awaited<ReturnType<typeof lstat>>;
  try {
    stats = await lstat(opts.directory);
  } catch (error: unknown) {
    const code = (error as NodeJS.ErrnoException | null)?.code;
    if (code !== "ENOENT" && code !== "ENOTDIR") {
      opts.onReadError?.({ path: opts.directory, error });
    }
    return [];
  }
  if (!(stats.isDirectory() && !stats.isSymbolicLink())) {
    return [];
  }
  let names: string[];
  try {
    names = await readdir(opts.directory);
  } catch (error: unknown) {
    opts.onReadError?.({ path: opts.directory, error });
    return [];
  }
  return names.flatMap((name): Candidate[] => {
    const holds = holdsForGeneratedComposeOverride(name);
    if (!holds) {
      return [];
    }
    const modeFixBlockedReason =
      opts.adoptionBound &&
      isAdoptionPinnedOverrideName({ kind: opts.kind, name })
        ? ADOPTION_PINNED_MODE_FIX_REASON
        : undefined;
    return [
      {
        path: join(opts.directory, name),
        holds,
        ...(modeFixBlockedReason ? { modeFixBlockedReason } : {}),
        // Managed gitignore/info-exclude checks handle `.internal/` and `.branch/`;
        // secrets-hygiene here checks and repairs only file permissions and links.
        ignore: null,
      },
    ];
  });
}

async function projectCandidates(opts: {
  readonly project: NonNullable<SecretsHygieneScope["project"]>;
  /** False when `.hack` is a link: its files are not listed. */
  readonly inspectProjectDir: boolean;
}): Promise<Candidate[]> {
  const { projectRoot, projectDir } = opts.project;
  const hackGitignore = resolve(projectDir, ".gitignore");
  const names = opts.inspectProjectDir
    ? await readdir(projectDir).catch(() => [] as string[])
    : [];
  const candidates: Candidate[] = names.flatMap((name): Candidate[] => {
    if (name === GENERATED_ENV_STATE_FILE) {
      return [
        {
          path: join(projectDir, name),
          holds: "generated env state",
          // Managed `.hack/.gitignore` and tracking checks in
          // `doctor-generated-files.ts` own `.env.state.json` gitignore rules;
          // secrets-hygiene checks and repairs only file mode and links here.
          ignore: null,
        },
      ];
    }
    const holds = holdsForProjectFile(name);
    return holds
      ? [
          {
            path: join(projectDir, name),
            holds,
            ignore: {
              projectRoot,
              gitignorePath: hackGitignore,
              entry: gitignoreLiteral(name),
            },
          },
        ]
      : [];
  });
  if (opts.inspectProjectDir) {
    const adoptionBound = await composeEnvOverrideAdoptionBound({ projectDir });
    candidates.push(
      ...(await generatedOverrideCandidates({
        directory: join(projectDir, ".internal"),
        kind: "internal",
        adoptionBound,
      })),
      ...(await generatedOverrideCandidates({
        directory: join(projectDir, ".branch"),
        kind: "branch",
        adoptionBound,
      }))
    );
  }
  candidates.push({
    path: join(projectRoot, PROJECT_ENV_KEY_FILENAME),
    holds: "the project env key",
    ignore: {
      projectRoot,
      gitignorePath: join(projectRoot, ".gitignore"),
      entry: gitignoreLiteral(PROJECT_ENV_KEY_FILENAME),
    },
  });
  return candidates;
}

/** Mode, link and ownership findings for one existing file. */
function fileFindings(opts: {
  readonly candidate: Candidate;
  readonly stats: Stats;
  readonly name: string;
}): SecretsHygieneFinding[] {
  const { candidate, stats, name } = opts;
  if (stats.isSymbolicLink()) {
    return [
      {
        status: "error",
        path: candidate.path,
        message: `${name} is a symbolic link; Hack refuses to read or write ${candidate.holds} through a link. Replace it with a regular file.`,
        fix: null,
      },
    ];
  }
  if (!stats.isFile()) {
    return [];
  }
  if (stats.uid !== process.getuid?.()) {
    return [
      {
        status: "warn",
        path: candidate.path,
        message: `${name} holds ${candidate.holds} but is owned by another user (uid ${stats.uid}); Hack leaves it unchanged.`,
        fix: null,
      },
    ];
  }
  if ((stats.mode & 0o077) === 0) {
    return [];
  }
  if (candidate.modeFixBlockedReason) {
    return [
      {
        status: "warn",
        path: candidate.path,
        message: `${name} holds ${candidate.holds} and is readable or writable by other users (mode ${octal(stats.mode)}); ${candidate.modeFixBlockedReason}.`,
        fix: null,
      },
    ];
  }
  const mode = stats.mode & 0o7700;
  return [
    {
      status: "warn",
      path: candidate.path,
      message: `${name} holds ${candidate.holds} and is readable or writable by other users (mode ${octal(stats.mode)}); --fix sets ${octal(mode)}.`,
      fix: { kind: "chmod", path: candidate.path, stats, mode },
    },
  ];
}

/** Git findings for a secret-bearing file inside a checkout. */
async function gitFindings(opts: {
  readonly candidate: Candidate;
  readonly name: string;
}): Promise<SecretsHygieneFinding[]> {
  const { candidate, name } = opts;
  const ignore = candidate.ignore;
  if (!ignore) {
    return [];
  }
  const target = {
    projectRoot: ignore.projectRoot,
    path: ignore.gitPath ?? candidate.path,
  };
  if (await isGitTrackedOrUnknownProjectPath(target)) {
    if (candidate.holds === "an encrypted secret store") {
      // Ciphertext only: a committed store is exposed while its key is too
      // (the key's own check is an error); some projects commit the store.
      return [
        {
          status: "warn",
          path: candidate.path,
          message: `git tracks ${name} (or cannot say whether it does), an encrypted secret store: anyone with the repository has its ciphertext, so keep its key out of git; to stop sharing it, ${untrackAdvice(ignore.gitPath ?? candidate.path, ignore.projectRoot)}.`,
          fix: null,
        },
      ];
    }
    return [
      {
        status: "error",
        path: candidate.path,
        message: `git tracks ${name} (or cannot say whether it does), and it holds ${candidate.holds}: ${untrackAdvice(ignore.gitPath ?? candidate.path, ignore.projectRoot)}, then treat what it held as exposed.`,
        fix: null,
      },
    ];
  }
  if ((await isGitIgnoredProjectEnvPath(target)) === false) {
    const rel = relative(ignore.projectRoot, ignore.gitignorePath);
    const where = isOutside(rel) ? ignore.gitignorePath : rel;
    // An entry must be exactly one literal pattern line. A name holding a
    // line break or other control character (a committed configuration can
    // choose one, to add a second, negating line) or ending in a space
    // (trimmed by the ignore-file writer) is left to the user.
    if (
      UNWRITABLE_IGNORE_ENTRY.test(ignore.entry) ||
      ignore.entry.endsWith("\\ ")
    ) {
      return [
        {
          status: "warn",
          path: candidate.path,
          message: `git does not ignore ${name}, which holds ${candidate.holds}; its name has a line break, a control character or a trailing space, so add an ignore entry for it to ${displayPath(where)} by hand.`,
          fix: null,
        },
      ];
    }
    if (ignore.manual === true) {
      return [
        {
          status: "warn",
          path: candidate.path,
          message: `${name} holds ${candidate.holds} inside the git work tree at ${displayPath(ignore.projectRoot)}, which does not ignore it; add '${displayPath(ignore.entry)}' to ${displayPath(ignore.gitignorePath)} by hand, or move it out of that tree.`,
          fix: null,
        },
      ];
    }
    return [
      {
        status: "warn",
        path: candidate.path,
        message: `git does not ignore ${name}, which holds ${candidate.holds}; --fix adds '${displayPath(ignore.entry)}' to ${displayPath(where)}.`,
        fix: {
          kind: "ignore",
          gitignorePath: ignore.gitignorePath,
          entry: ignore.entry,
          verify: target,
        },
      },
    ];
  }
  return [];
}

/**
 * An entry's metadata, `"absent"` only when the path does not exist, or the
 * error code when it could not be inspected (for example a directory on the
 * way the user cannot search): an inspection failure is never read as
 * absence, so it can never produce a clean result (HACK-2165).
 */
async function inspectEntry(
  path: string
): Promise<Stats | "absent" | { readonly error: string }> {
  try {
    return await lstat(path);
  } catch (error: unknown) {
    const code =
      error && typeof error === "object" && "code" in error
        ? String((error as { code: unknown }).code)
        : "unknown";
    return code === "ENOENT" || code === "ENOTDIR" ? "absent" : { error: code };
  }
}

function uninspectableFinding(opts: {
  readonly path: string;
  readonly name: string;
  readonly code: string;
}): SecretsHygieneFinding {
  return {
    status: "error",
    path: opts.path,
    message: `${opts.name} could not be inspected (${displayPath(opts.code)}), so Hack cannot tell whether it is private and kept out of git. Make it and its directories readable by your user, then run hack doctor again.`,
    fix: null,
  };
}

async function candidateFindings(opts: {
  readonly candidate: Candidate;
  readonly project: SecretsHygieneScope["project"];
  /**
   * The file is created later by its writer (a configured store or key):
   * when absent, git must already ignore where it will be created, so a
   * first write never produces a file git can collect.
   */
  readonly beforeCreation?: boolean;
}): Promise<SecretsHygieneFinding[]> {
  const entry = await inspectEntry(opts.candidate.path);
  const name = shown(opts.candidate.path, opts.project);
  if (typeof entry === "object" && "error" in entry) {
    return [
      uninspectableFinding({
        path: opts.candidate.path,
        name,
        code: entry.error,
      }),
    ];
  }
  const stats = entry === "absent" ? null : entry;
  if (!stats) {
    return opts.beforeCreation === true && opts.candidate.ignore
      ? await gitFindings({ candidate: opts.candidate, name })
      : [];
  }
  return [
    ...fileFindings({ candidate: opts.candidate, stats, name }),
    ...(stats.isSymbolicLink()
      ? []
      : await gitFindings({ candidate: opts.candidate, name })),
  ];
}

/** Target names whose staging leftovers to look for in `directory`. */
async function stagedNames(opts: {
  readonly directory: string;
  readonly names: readonly string[];
  readonly accept?: RegExp;
}): Promise<readonly string[]> {
  const found = new Set(opts.names);
  if (opts.accept) {
    for (const entry of await readdir(opts.directory).catch(() => [])) {
      const name = legacyStagingTargetName(entry);
      if (name && opts.accept.test(name)) {
        found.add(name);
      }
    }
  }
  return [...found];
}

async function leftoverFindings(opts: {
  readonly directory: string;
  readonly names: readonly string[];
  readonly accept?: RegExp;
  readonly now: number;
  readonly project: SecretsHygieneScope["project"];
}): Promise<SecretsHygieneFinding[]> {
  const leftovers = await findStagingLeftovers({
    directory: opts.directory,
    names: await stagedNames(opts),
    now: opts.now,
  });
  return leftovers.map((leftover) => ({
    status: "warn" as const,
    path: leftover.path,
    message: `${shown(leftover.path, opts.project)} is a staging copy left by an interrupted Hack write, and may hold secret values; --fix removes it.`,
    fix: { kind: "remove_leftover" as const, leftover },
  }));
}

/**
 * Git metadata for a configured store or key file: one inside the project
 * checkout must be untracked and ignored like the project's own secrets (an
 * anchored entry in the root `.gitignore`); one outside it is exempt.
 * Containment is decided on resolved paths (the root, and the file itself
 * when it is a regular file, else its directory; links followed and, where
 * the platform's realpath returns it, in their stored case), so an alias
 * spelling of an in-checkout path is still checked; git is then asked about
 * that resolved spelling.
 */
/**
 * `path` resolved through its nearest existing ancestor (links followed),
 * with the components that do not exist yet appended; null when nothing on
 * the way can be resolved.
 */
async function resolveExisting(path: string): Promise<string | null> {
  const missing: string[] = [];
  let current = path;
  while (true) {
    const real = await realpathOrMissing(current);
    if (real === "unknown") {
      return null;
    }
    if (real) {
      return join(real, ...missing.reverse());
    }
    const parent = dirname(current);
    if (parent === current) {
      return null;
    }
    missing.push(basename(current));
    current = parent;
  }
}

async function inProjectIgnore(opts: {
  readonly path: string;
  readonly project: SecretsHygieneScope["project"];
}): Promise<Candidate["ignore"]> {
  if (!opts.project) {
    return null;
  }
  const root = await realpath(opts.project.projectRoot).catch(() => null);
  const dir = await resolveExisting(dirname(opts.path));
  if (!(root && dir)) {
    return null;
  }
  // A regular file is resolved itself, so its name is in its stored case
  // too; a link at the final component is not followed (its own name is
  // what a commit would carry).
  const entry = await lstat(opts.path).catch(() => null);
  const resolved =
    entry?.isFile() === true
      ? await realpath(opts.path).catch(() => join(dir, basename(opts.path)))
      : join(dir, basename(opts.path));
  const rel = relative(root, resolved);
  if (rel === "" || isOutside(rel)) {
    return null;
  }
  return {
    projectRoot: root,
    gitPath: resolved,
    gitignorePath: join(opts.project.projectRoot, ".gitignore"),
    entry: `/${rel.split(sep).map(gitignoreLiteral).join("/")}`,
  };
}

/**
 * The git work tree containing `path` (as git finds it from its nearest
 * existing directory), null when there is none, or "unknown" when a checkout
 * marker shows one but git cannot name it (HACK-2165). A path inside a git
 * directory itself is in no work tree.
 */
async function containingWorkTree(
  path: string
): Promise<string | null | "unknown"> {
  const dir = await nearestExistingDirectory(dirname(path));
  if (dir === null) {
    return "unknown";
  }
  if (!(await isInsideGitCheckoutMarker({ startDir: dir }))) {
    return null;
  }
  const answer = await gitAnswer(dir, [
    "rev-parse",
    "--is-inside-work-tree",
    "--is-inside-git-dir",
  ]);
  const [inWorkTree, inGitDir] = answer?.split("\n") ?? [];
  if (inGitDir === "true" && inWorkTree === "false") {
    return null;
  }
  if (inWorkTree !== "true") {
    return "unknown";
  }
  const top = await gitAnswer(dir, ["rev-parse", "--show-toplevel"]);
  return top
    ? ((await realpath(top).catch(() => null)) ?? "unknown")
    : "unknown";
}

/**
 * The resolved nearest directory of `path` that exists (git runs there); null
 * when a directory on the way cannot be inspected.
 */
async function nearestExistingDirectory(path: string): Promise<string | null> {
  let current = path;
  while (true) {
    const real = await realpathOrMissing(current);
    if (real === "unknown") {
      return null;
    }
    if (real !== null) {
      return real;
    }
    const parent = dirname(current);
    if (parent === current) {
      return null;
    }
    current = parent;
  }
}

async function gitAnswer(
  dir: string,
  args: readonly string[]
): Promise<string | null> {
  try {
    const proc = Bun.spawn(["git", "-C", dir, ...args], {
      env: childEnvironment(),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
    });
    const [out, code] = await Promise.all([
      new Response(proc.stdout).text(),
      proc.exited,
    ]);
    return code === 0 && out.trim() !== "" ? out.trim() : null;
  } catch {
    return null;
  }
}

/**
 * Git metadata for a configured store or key outside the project tree that
 * another work tree contains (a home directory kept in git, say): checked
 * there, reported without a repair. An error finding when git cannot name it.
 */
async function otherWorkTreeIgnore(opts: {
  readonly path: string;
  readonly name: string;
  readonly holds: Holds;
}): Promise<Candidate["ignore"] | SecretsHygieneFinding> {
  const root = await containingWorkTree(opts.path);
  if (root === null) {
    return null;
  }
  if (root === "unknown") {
    return {
      status: "error",
      path: opts.path,
      message: `${opts.name} holds ${opts.holds} inside a git checkout, but git could not name its work tree to check whether it tracks or ignores it; make git work there, or move it out of the checkout.`,
      fix: null,
    };
  }
  const dir = await resolveExisting(dirname(opts.path));
  // As in the project: an existing regular file is resolved itself, so its
  // name is in its stored case; a final link is not followed.
  const entry = await lstat(opts.path).catch(() => null);
  const resolved =
    entry?.isFile() === true
      ? await realpath(opts.path).catch(() =>
          join(dir ?? dirname(opts.path), basename(opts.path))
        )
      : join(dir ?? dirname(opts.path), basename(opts.path));
  const rel = relative(root, resolved);
  if (rel === "" || isOutside(rel)) {
    return null;
  }
  return {
    projectRoot: root,
    gitPath: resolved,
    gitignorePath: join(root, ".gitignore"),
    entry: `/${rel.split(sep).map(gitignoreLiteral).join("/")}`,
    manual: true,
  };
}

/**
 * Whether `path` is in a git work tree nested inside the project (a separate
 * repository below the project root): then that repository, not the
 * project's, decides whether git collects it. A work tree at or above the
 * project root (the project itself, or a monorepo around it) is not nested.
 * An unknown answer counts as nested, so the caller's checks report it.
 */
async function inNestedWorkTree(opts: {
  readonly path: string;
  readonly project: SecretsHygieneScope["project"];
}): Promise<boolean> {
  if (!opts.project) {
    return false;
  }
  const top = await containingWorkTree(opts.path);
  if (top === null) {
    return false;
  }
  if (top === "unknown") {
    return true;
  }
  const root = await realpath(opts.project.projectRoot).catch(() => null);
  if (root === null) {
    return true;
  }
  const rel = relative(root, top);
  return rel !== "" && !isOutside(rel);
}

async function storeFindings(opts: {
  readonly store: SecretsHygieneScope["stores"][number];
  readonly storeKeyFromEnvironment: boolean;
  readonly project: SecretsHygieneScope["project"];
}): Promise<SecretsHygieneFinding[]> {
  const { storePath, keyPath } = opts.store;
  const findings: SecretsHygieneFinding[] = [];
  for (const candidate of [
    { path: storePath, holds: "an encrypted secret store" },
    { path: keyPath, holds: "an encrypted store key" },
  ] as const) {
    let ignore = await inProjectIgnore({
      path: candidate.path,
      project: opts.project,
    });
    if (
      ignore === null ||
      (await inNestedWorkTree({ path: candidate.path, project: opts.project }))
    ) {
      const other = await otherWorkTreeIgnore({
        path: candidate.path,
        name: shown(candidate.path, opts.project),
        holds: candidate.holds,
      });
      if (other !== null && "status" in other) {
        // Unknown: reported, and its other checks still run.
        findings.push(other);
      } else {
        ignore = other;
      }
    }
    findings.push(
      ...(await candidateFindings({
        candidate: { ...candidate, ignore },
        project: opts.project,
        beforeCreation: true,
      }))
    );
  }
  const store = await lstat(storePath).catch(() => null);
  // Only a key confirmed absent is "missing"; one that could not be
  // inspected is already reported above.
  const keyAbsent = (await inspectEntry(keyPath)) === "absent";
  if (
    store?.isFile() &&
    store.size > 0 &&
    keyAbsent &&
    !opts.storeKeyFromEnvironment
  ) {
    const keychainMayHoldKey =
      process.platform === "darwin" && !isKeychainDisabled();
    const keychain = keychainMayHoldKey
      ? " Hack can read it only if the system keychain still holds its key."
      : "";
    findings.push({
      status: keychainMayHoldKey ? "warn" : "error",
      path: storePath,
      message: `Encrypted secret store ${displayPath(storePath)}: store present, key missing, cannot be read (no key file at ${displayPath(keyPath)}; HACK_SECRETS_FILE_KEY is not set).${keychain} Restore the key file to read it. Hack never deletes a store or a key; remove the store yourself once you no longer need its values.`,
      fix: null,
    });
  }
  return findings;
}

/** Findings for the project's `.hack`, its root key, and their leftovers. */
async function projectFindings(opts: {
  readonly project: NonNullable<SecretsHygieneScope["project"]>;
  readonly now: number;
}): Promise<SecretsHygieneFinding[]> {
  const { project, now } = opts;
  const findings: SecretsHygieneFinding[] = [];
  // Env writers refuse a linked `.hack`; so does this inspection, so no fix
  // can reach files outside the project through it.
  const projectDir = await lstat(project.projectDir).catch(() => null);
  const inspectProjectDir =
    projectDir?.isDirectory() === true && !projectDir.isSymbolicLink();
  if (projectDir && !inspectProjectDir) {
    findings.push({
      status: "error",
      path: project.projectDir,
      message: `${shown(project.projectDir, project)} is a symbolic link or not a directory; Hack does not read, write or fix env files through it. Replace it with a regular directory.`,
      fix: null,
    });
  }
  if (inspectProjectDir) {
    const listed = await readdir(project.projectDir).then(
      () => null,
      (error: unknown) =>
        error && typeof error === "object" && "code" in error
          ? String((error as { code: unknown }).code)
          : "unknown"
    );
    if (listed !== null) {
      findings.push(
        uninspectableFinding({
          path: project.projectDir,
          name: shown(project.projectDir, project),
          code: listed,
        })
      );
    }
  }
  const projectDirEntry = await inspectEntry(project.projectDir);
  if (typeof projectDirEntry === "object" && "error" in projectDirEntry) {
    findings.push(
      uninspectableFinding({
        path: project.projectDir,
        name: shown(project.projectDir, project),
        code: projectDirEntry.error,
      })
    );
  }
  for (const candidate of await projectCandidates({
    project,
    inspectProjectDir,
  })) {
    findings.push(...(await candidateFindings({ candidate, project })));
  }
  if (inspectProjectDir) {
    findings.push(
      ...(await leftoverFindings({
        directory: project.projectDir,
        names: [".env", "hack.env.local.yaml"],
        accept: HACK_DIR_STAGED,
        now,
        project,
      }))
    );
  }
  findings.push(
    ...(await leftoverFindings({
      directory: project.projectRoot,
      names: [PROJECT_ENV_KEY_FILENAME],
      now,
      project,
    }))
  );
  return findings;
}

async function sharedKeyFindings(opts: {
  readonly path: string;
  readonly now: number;
}): Promise<SecretsHygieneFinding[]> {
  const candidate: Candidate = {
    path: opts.path,
    holds: "the project env key",
    ignore: null,
  };
  return [
    ...(await candidateFindings({ candidate, project: null })),
    ...(await leftoverFindings({
      directory: dirname(opts.path),
      names: [basename(opts.path)],
      now: opts.now,
      project: null,
    })),
  ];
}

/** A store finding, without its fix when its path is outside the store's fix roots. */
async function withinFixRoots(opts: {
  readonly finding: SecretsHygieneFinding;
  readonly roots: readonly string[] | undefined;
}): Promise<SecretsHygieneFinding> {
  const { finding } = opts;
  if (
    !finding.fix ||
    (await fixAllowed({ path: finding.path, roots: opts.roots }))
  ) {
    return finding;
  }
  return {
    ...finding,
    message: `${finding.message} --fix leaves it: the project's configuration names this path, which is outside the project and the Hack home.`,
    fix: null,
  };
}

async function allStoreFindings(opts: {
  readonly scope: SecretsHygieneScope;
  readonly now: number;
}): Promise<SecretsHygieneFinding[]> {
  const { scope } = opts;
  const findings: SecretsHygieneFinding[] = [];
  const storeDirs = new Map<string, Set<string>>();
  for (const store of scope.stores) {
    for (const finding of await storeFindings({
      store,
      storeKeyFromEnvironment: scope.storeKeyFromEnvironment,
      project: scope.project,
    })) {
      findings.push(await withinFixRoots({ finding, roots: store.fixRoots }));
    }
    for (const path of [store.storePath, store.keyPath]) {
      // Leftovers are swept only where a fix is allowed.
      if (await fixAllowed({ path, roots: store.fixRoots })) {
        const names = storeDirs.get(dirname(path)) ?? new Set<string>();
        names.add(basename(path));
        storeDirs.set(dirname(path), names);
      }
    }
  }
  for (const [directory, names] of storeDirs) {
    findings.push(
      ...(await leftoverFindings({
        directory,
        names: [...names],
        now: opts.now,
        project: null,
      }))
    );
  }
  return findings;
}

/** All findings for a scope; reads metadata, listings and git only. */
export async function inspectSecretsHygiene(
  scope: SecretsHygieneScope
): Promise<readonly SecretsHygieneFinding[]> {
  const now = scope.now ?? Date.now();
  const findings: SecretsHygieneFinding[] = [
    ...(scope.project
      ? await projectFindings({ project: scope.project, now })
      : []),
    ...(scope.sharedKeyPath
      ? await sharedKeyFindings({ path: scope.sharedKeyPath, now })
      : []),
    ...(await allStoreFindings({ scope, now })),
  ];
  for (const stale of await findStaleMuxEnvironments({
    ...(scope.tmpDir ? { tmpDir: scope.tmpDir } : {}),
    now,
  })) {
    findings.push({
      status: "warn",
      path: stale.root,
      message: `${displayPath(stale.root)} holds env values staged for a terminal session that never ran (older than ${MUX_ENVIRONMENT_TTL_MS / 60_000} minutes); --fix removes it.`,
      fix: { kind: "remove_mux", stale },
    });
  }
  // A file current resolution reads is live, whatever its name or place
  // looks like: it is never offered for removal (HACK-2165).
  const live = await livePaths(scope);
  const kept: SecretsHygieneFinding[] = [];
  for (const finding of findings) {
    const fix = finding.fix;
    if (fix?.kind !== "remove_leftover" && fix?.kind !== "remove_mux") {
      kept.push(finding);
    } else if (!(await anyLive({ paths: removalTargets(fix), live }))) {
      kept.push({ ...finding, fix: { ...fix, scope } });
    }
  }
  findings.splice(0, findings.length, ...kept);
  return await Promise.all(findings.map(withGuard));
}

/** The directory a fix changes. */
function fixDirectory(fix: SecretsHygieneFix): string {
  switch (fix.kind) {
    case "chmod":
      return dirname(fix.path);
    case "ignore":
      return dirname(fix.gitignorePath);
    case "remove_leftover":
      return dirname(fix.leftover.path);
    default:
      return dirname(fix.stale.root);
  }
}

async function withGuard(
  finding: SecretsHygieneFinding
): Promise<SecretsHygieneFinding> {
  if (!finding.fix) {
    return finding;
  }
  const path = fixDirectory(finding.fix);
  const info = await stat(path).catch(() => null);
  // A directory that can't be identified gets no fix.
  return info?.isDirectory()
    ? { ...finding, guard: { path, dev: info.dev, ino: info.ino } }
    : { ...finding, fix: null };
}

async function guardHolds(guard: DirectoryGuard | undefined): Promise<boolean> {
  if (!guard) {
    return false;
  }
  const info = await stat(guard.path).catch(() => null);
  return (
    info?.isDirectory() === true &&
    info.dev === guard.dev &&
    info.ino === guard.ino
  );
}

/** Tightens a file in place through a no-follow handle, if it is still the one found. */
async function tightenMode(
  fix: Extract<SecretsHygieneFix, { kind: "chmod" }>
): Promise<boolean> {
  const file = await open(
    fix.path,
    constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK
  );
  try {
    const current = await file.stat();
    if (
      !current.isFile() ||
      current.dev !== fix.stats.dev ||
      current.ino !== fix.stats.ino
    ) {
      return false;
    }
    await file.chmod(fix.mode);
    return true;
  } finally {
    await file.close();
  }
}

/**
 * The text of a regular file read through a no-follow, non-blocking handle;
 * null when it cannot be opened or read as one (never "absent": a caller
 * checked that it exists).
 */
async function readRegularFileText(path: string): Promise<string | null> {
  const file = await open(
    path,
    constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK
  ).catch(() => null);
  if (!file) {
    return null;
  }
  try {
    const info = await file.stat();
    return info.isFile() ? await file.readFile("utf8") : null;
  } catch {
    return null;
  } finally {
    await file.close();
  }
}

/**
 * Adds the entry to the ignore file, merging into exactly the bytes read
 * here: an existing file that cannot be read is never rewritten (a reader
 * that turned the failure into "absent" would replace the user's rules
 * with this one entry), and the write is a compare-and-swap against those
 * bytes, so a file that changed meanwhile is left alone.
 */
async function addIgnoreEntry(
  fix: Extract<SecretsHygieneFix, { kind: "ignore" }>
): Promise<boolean> {
  const existing = await lstat(fix.gitignorePath).catch(() => null);
  if (existing && !existing.isFile()) {
    return false;
  }
  const current = existing
    ? await readRegularFileText(fix.gitignorePath)
    : null;
  if (existing && current === null) {
    return false;
  }
  const present = (current ?? "")
    .split("\n")
    .some((line) => gitignoreLinePattern(line) === fix.entry);
  if (!present) {
    const base =
      current === null || current === "" || current.endsWith("\n")
        ? (current ?? "")
        : `${current}\n`;
    const addition = `${base === "" ? "" : "\n"}# machine-local secrets (hack doctor --fix)\n${fix.entry}\n`;
    await writeTextFileAtomicIfChanged(fix.gitignorePath, base + addition, {
      expectedExisting: current,
      // Publish onto the entry admitted above, never through a link put there
      // since (by another user, in a shared directory).
      noFollowTarget: true,
    });
  }
  // Applied only when git now ignores the file (a later rule may re-include it).
  return (await isGitIgnoredProjectEnvPath(fix.verify)) === true;
}

/**
 * Applies every fixable finding and reports each change (or why one was
 * left) through `report`; no line holds a value. Returns the counts.
 */
export async function applySecretsHygieneFixes(opts: {
  readonly findings: readonly SecretsHygieneFinding[];
  readonly report: (line: string) => void;
  /**
   * The scope as configured now. Before each removal it is resolved again
   * and the target must be live in neither it nor the inspection's scope; a
   * removal is refused when it cannot be resolved. Without it, only the
   * inspection's scope is asked again (its files, not its configuration).
   */
  readonly currentScope?: () => Promise<SecretsHygieneScope>;
}): Promise<{ readonly applied: number; readonly skipped: number }> {
  let applied = 0;
  let skipped = 0;
  const done = new Set<string>();
  for (const finding of opts.findings) {
    const fix = finding.fix;
    if (!fix) {
      continue;
    }
    const key =
      fix.kind === "ignore"
        ? `${fix.gitignorePath}\0${fix.entry}`
        : finding.path;
    if (done.has(key)) {
      continue;
    }
    done.add(key);
    let changed = false;
    try {
      changed =
        (await guardHolds(finding.guard)) &&
        (await applyFix({ fix, currentScope: opts.currentScope }));
    } catch {
      changed = false;
    }
    if (changed) {
      applied += 1;
      opts.report(describeApplied({ fix, path: finding.path }));
    } else {
      skipped += 1;
      opts.report(
        `Left unchanged (it changed or could not be updated): ${displayPath(finding.path)}`
      );
    }
  }
  return { applied, skipped };
}

/** What a removal can remove (see `muxRemovalTargets`). */
function removalTargets(
  fix: Extract<SecretsHygieneFix, { kind: "remove_leftover" | "remove_mux" }>
): readonly string[] {
  return fix.kind === "remove_leftover"
    ? [fix.leftover.path]
    : muxRemovalTargets(fix.stale.root);
}

async function anyLive(opts: {
  readonly paths: readonly string[];
  readonly live: ReadonlySet<string> | "unknown";
}): Promise<boolean> {
  for (const path of opts.paths) {
    if (await isLive({ path, live: opts.live })) {
      return true;
    }
  }
  return false;
}

/**
 * Whether a removal may still go ahead: its targets are live in neither the
 * inspection's scope nor the current one (resolved again here, so a
 * configuration edit since inspection counts). Any failure to resolve
 * refuses the removal. The automatic payload sweep makes the same decision
 * through the same function (`removalAllowed`, HACK-2181).
 */
async function removalStillSafe(opts: {
  readonly fix: Extract<
    SecretsHygieneFix,
    { kind: "remove_leftover" | "remove_mux" }
  >;
  readonly currentScope?: () => Promise<SecretsHygieneScope>;
}): Promise<boolean> {
  const inspected = opts.fix.scope;
  return await removalAllowed({
    targets: removalTargets(opts.fix),
    scopes: [
      ...(inspected ? [() => Promise.resolve(inspected)] : []),
      ...(opts.currentScope ? [opts.currentScope] : []),
    ],
  });
}

/** Applies one fix; false when it no longer applies. */
async function applyFix(opts: {
  readonly fix: SecretsHygieneFix;
  readonly currentScope?: () => Promise<SecretsHygieneScope>;
}): Promise<boolean> {
  const { fix } = opts;
  switch (fix.kind) {
    case "chmod":
      return await tightenMode(fix);
    case "ignore":
      return await addIgnoreEntry(fix);
    case "remove_leftover":
      return (
        (await removalStillSafe({ fix, currentScope: opts.currentScope })) &&
        (await removeStagingLeftover(fix.leftover))
      );
    default:
      return (
        (await removalStillSafe({ fix, currentScope: opts.currentScope })) &&
        (await removeStaleMuxEnvironment(fix.stale))
      );
  }
}

function describeApplied(opts: {
  readonly fix: SecretsHygieneFix;
  readonly path: string;
}): string {
  const { fix } = opts;
  switch (fix.kind) {
    case "chmod":
      return `Set mode ${octal(fix.mode)} on ${displayPath(opts.path)}`;
    case "ignore":
      return `Added '${displayPath(fix.entry)}' to ${displayPath(fix.gitignorePath)}`;
    case "remove_leftover":
      return `Removed leftover staging copy ${displayPath(opts.path)}`;
    default:
      return `Removed stale terminal-session env payload ${displayPath(opts.path)}`;
  }
}

export type ProjectEnvPermFixedItem = {
  readonly path: string;
  readonly previousMode: string;
  readonly mode: string;
};

export type ProjectEnvPermAlreadyPrivateItem = {
  readonly path: string;
  readonly mode: string;
};

export type ProjectEnvPermSkippedItem = {
  readonly path: string;
  readonly mode: string | null;
  readonly reason: string;
};

export type ProjectEnvPermsFixResult = {
  readonly fixed: readonly ProjectEnvPermFixedItem[];
  readonly alreadyPrivate: readonly ProjectEnvPermAlreadyPrivateItem[];
  readonly skipped: readonly ProjectEnvPermSkippedItem[];
  readonly errors: readonly ProjectEnvPermSkippedItem[];
};

const TARGET_PRIVATE_MODE = 0o600;

async function projectEnvPermCandidates(opts: {
  readonly project: NonNullable<SecretsHygieneScope["project"]>;
  readonly errors: ProjectEnvPermSkippedItem[];
}): Promise<Candidate[]> {
  const { projectDir } = opts.project;
  const recordReadError = (failure: {
    readonly path: string;
    readonly error: unknown;
  }) => {
    opts.errors.push({
      path: shown(failure.path, opts.project),
      mode: null,
      reason:
        failure.error instanceof Error
          ? failure.error.message
          : "failed to list directory",
    });
  };
  let names: string[];
  try {
    names = await readdir(projectDir);
  } catch (error: unknown) {
    recordReadError({ path: projectDir, error });
    names = [];
  }
  const candidates: Candidate[] = names.flatMap((name): Candidate[] => {
    if (name === GENERATED_ENV_STATE_FILE) {
      return [
        {
          path: join(projectDir, name),
          holds: "generated env state",
          ignore: null,
        },
      ];
    }
    const holds = holdsForProjectFile(name);
    return holds ? [{ path: join(projectDir, name), holds, ignore: null }] : [];
  });
  const adoptionBound = await composeEnvOverrideAdoptionBound({
    projectDir,
  });
  candidates.push(
    ...(await generatedOverrideCandidates({
      directory: join(projectDir, ".internal"),
      kind: "internal",
      adoptionBound,
      onReadError: recordReadError,
    })),
    ...(await generatedOverrideCandidates({
      directory: join(projectDir, ".branch"),
      kind: "branch",
      adoptionBound,
      onReadError: recordReadError,
    }))
  );
  return candidates.sort((left, right) => left.path.localeCompare(right.path));
}

async function fixProjectEnvPermCandidate(opts: {
  readonly candidate: Candidate;
  readonly project: NonNullable<SecretsHygieneScope["project"]>;
  readonly uid: number | null;
  readonly fixed: ProjectEnvPermFixedItem[];
  readonly alreadyPrivate: ProjectEnvPermAlreadyPrivateItem[];
  readonly skipped: ProjectEnvPermSkippedItem[];
  readonly errors: ProjectEnvPermSkippedItem[];
}): Promise<void> {
  const label = shown(opts.candidate.path, opts.project);
  let stats: Awaited<ReturnType<typeof lstat>>;
  try {
    stats = await lstat(opts.candidate.path);
  } catch (error: unknown) {
    const code = (error as NodeJS.ErrnoException | null)?.code;
    if (code !== "ENOENT" && code !== "ENOTDIR") {
      opts.errors.push({
        path: label,
        mode: null,
        reason:
          error instanceof Error ? error.message : "failed to inspect file",
      });
    }
    return;
  }
  if (stats.isSymbolicLink() || !stats.isFile()) {
    opts.skipped.push({
      path: label,
      mode: null,
      reason: "not a regular file",
    });
    return;
  }
  if (opts.uid !== null && stats.uid !== opts.uid) {
    opts.skipped.push({
      path: label,
      mode: octal(stats.mode),
      reason: "owned by another user",
    });
    return;
  }
  if ((stats.mode & 0o077) === 0) {
    opts.alreadyPrivate.push({ path: label, mode: octal(stats.mode) });
    return;
  }
  if (opts.candidate.modeFixBlockedReason) {
    opts.skipped.push({
      path: label,
      mode: octal(stats.mode),
      reason: opts.candidate.modeFixBlockedReason,
    });
    return;
  }
  try {
    const updated = await tightenMode({
      kind: "chmod",
      path: opts.candidate.path,
      stats,
      mode: TARGET_PRIVATE_MODE,
    });
    if (updated) {
      opts.fixed.push({
        path: label,
        previousMode: octal(stats.mode),
        mode: octal(TARGET_PRIVATE_MODE),
      });
    } else {
      opts.skipped.push({
        path: label,
        mode: octal(stats.mode),
        reason: "file changed during permission update",
      });
    }
  } catch (error: unknown) {
    opts.errors.push({
      path: label,
      mode: octal(stats.mode),
      reason:
        error instanceof Error ? error.message : "failed to update file mode",
    });
  }
}

/**
 * Focused permission repair (`hack env fix-perms`, HACK-3250): sets mode 0600
 * on group/other-readable machine-local env layers, plaintext `.hack/.env*`
 * files, and generated env/override files in `.hack/` owned by the current
 * user. Never follows symlinks, never edits file contents or `.gitignore`, and
 * leaves adoption-pinned overrides untouched until adoption is rolled back.
 */
export async function fixProjectEnvFilePerms(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly throttleDir?: string;
}): Promise<ProjectEnvPermsFixResult> {
  const project = {
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
  };
  const fixed: ProjectEnvPermFixedItem[] = [];
  const alreadyPrivate: ProjectEnvPermAlreadyPrivateItem[] = [];
  const skipped: ProjectEnvPermSkippedItem[] = [];
  const errors: ProjectEnvPermSkippedItem[] = [];

  const dirInfo = await lstat(opts.projectDir).catch(() => null);
  if (!(dirInfo?.isDirectory() && !dirInfo.isSymbolicLink())) {
    errors.push({
      path: shown(opts.projectDir, project),
      mode: null,
      reason: ".hack is a symlink or not a directory",
    });
    return { fixed, alreadyPrivate, skipped, errors };
  }

  const uid = typeof process.getuid === "function" ? process.getuid() : null;
  const candidates = await projectEnvPermCandidates({ project, errors });

  for (const candidate of candidates) {
    await fixProjectEnvPermCandidate({
      candidate,
      project,
      uid,
      fixed,
      alreadyPrivate,
      skipped,
      errors,
    });
  }

  if (errors.length === 0 && (fixed.length > 0 || skipped.length === 0)) {
    await clearLooseEnvLayerWarningThrottle({
      projectDir: opts.projectDir,
      throttleDir: opts.throttleDir,
    });
  }

  return { fixed, alreadyPrivate, skipped, errors };
}
