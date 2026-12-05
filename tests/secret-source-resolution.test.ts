/**
 * Which directories a provider program must not come from, and what happens
 * when that cannot be established (HACK-2882).
 *
 * Repositories here are real ones made with the fixture git. The code under
 * test never runs `git`; a recording stand-in on PATH proves it. The only
 * `op` is a script this file writes, named by an explicit lookup path.
 */
import { afterEach, beforeEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rename,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  ProjectEnvSourceFailedError,
  resolveExternalEnvReferences,
  secretSourceForbiddenRoots,
} from "../src/lib/secret-source-resolution.ts";
import { runFixtureGit } from "./helpers/fixture-git.ts";

const REFERENCE = "op://synthetic-vault/synthetic-item/field";
const VALUE = "synthetic-resolved-value-77e1";

let root: string;
let calls: string;

beforeEach(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-ref-roots-")));
  calls = join(root, "op-calls.log");
});

afterEach(async () => {
  await rm(root, { recursive: true, force: true });
});

async function git(cwd: string, args: readonly string[]): Promise<void> {
  const result = await runFixtureGit({ args: [...args], cwd });
  expect(result.exitCode).toBe(0);
}

/** A repository with one commit, so worktrees can be added. */
async function repository(name: string): Promise<string> {
  const path = join(root, name);
  await mkdir(path, { recursive: true });
  await git(path, ["init", "--quiet", "-b", "main"]);
  await writeFile(join(path, "README"), "fixture\n");
  await git(path, ["add", "README"]);
  await git(path, ["commit", "--quiet", "-m", "fixture"]);
  return path;
}

async function fakeOp(path: string): Promise<string> {
  await mkdir(join(path, ".."), { recursive: true });
  await writeFile(
    path,
    [
      "#!/bin/sh",
      "PATH=/usr/bin:/bin; export PATH",
      `printf 'ran %s\\n' "$0" >> "${calls}"`,
      `printf '%s' '${VALUE}'`,
      "",
    ].join("\n")
  );
  await chmod(path, 0o755);
  return path;
}

async function resolveWith(projectRoot: string, op: string) {
  return await resolveExternalEnvReferences({
    projectRoot,
    references: [{ key: "API_TOKEN", provider: "op", reference: REFERENCE }],
    // The one candidate, whatever else is installed on this machine.
    env: { PATH: join(root, "empty"), HACK_OP_PATH: op },
  }).then(
    (values) => ({ ok: true as const, value: values.get("API_TOKEN") }),
    (error: unknown) => ({ ok: false as const, error })
  );
}

async function ranOp(): Promise<boolean> {
  return await Bun.file(calls).exists();
}

test("a project outside any repository forbids only itself", async () => {
  const project = join(root, "plain", "project");
  await mkdir(project, { recursive: true });
  expect(await secretSourceForbiddenRoots({ projectRoot: project })).toEqual([
    project,
  ]);
  const outside = await fakeOp(join(root, "tools", "op"));
  expect(await resolveWith(project, outside)).toEqual({
    ok: true,
    value: VALUE,
  });
});

test("a project in a subdirectory forbids the whole checkout it is in", async () => {
  const repo = await repository("repo");
  const project = join(repo, "apps", "api");
  await mkdir(project, { recursive: true });
  const roots = await secretSourceForbiddenRoots({ projectRoot: project });
  expect(roots).toContain(project);
  expect(roots).toContain(repo);

  // A program elsewhere in the repository, outside the project directory.
  const planted = await fakeOp(join(repo, "bin", "op"));
  const result = await resolveWith(project, planted);
  expect(result.ok).toBe(false);
  expect(await ranOp()).toBe(false);
});

test("every checkout of the repository is forbidden, from the main one or from a linked one", async () => {
  const repo = await repository("repo");
  // Names git's line-based listing would mangle: a trailing space, and a
  // line feed in the middle.
  const spaced = join(root, "checkout ");
  const split = join(root, "check\nout");
  await git(repo, ["worktree", "add", "--quiet", "-b", "one", spaced]);
  await git(repo, ["worktree", "add", "--quiet", "-b", "two", split]);

  for (const projectRoot of [repo, spaced, split]) {
    const roots = await secretSourceForbiddenRoots({ projectRoot });
    expect(roots).not.toBe("unknown");
    for (const checkout of [repo, spaced, split]) {
      expect(roots).toContain(checkout);
    }
  }

  // A program in a sibling checkout is never run, whichever one the project
  // is in; a link to it from outside is followed first.
  const planted = await fakeOp(join(spaced, "bin", "op"));
  await mkdir(join(root, "links"));
  await symlink(planted, join(root, "links", "op"));
  for (const op of [planted, join(root, "links", "op")]) {
    const result = await resolveWith(split, op);
    expect(result.ok).toBe(false);
  }
  expect(await ranOp()).toBe(false);

  // One outside every checkout runs.
  const outside = await fakeOp(join(root, "tools", "op"));
  expect(await resolveWith(split, outside)).toEqual({ ok: true, value: VALUE });
});

test("a worktree that was deleted without pruning does not block resolution", async () => {
  const repo = await repository("repo");
  const gone = join(root, "gone");
  await git(repo, ["worktree", "add", "--quiet", "-b", "gone", gone]);
  await rm(gone, { recursive: true, force: true });
  const roots = await secretSourceForbiddenRoots({ projectRoot: repo });
  expect(roots).not.toBe("unknown");
  expect(roots).toContain(gone);
  const outside = await fakeOp(join(root, "tools", "op"));
  expect(await resolveWith(repo, outside)).toEqual({ ok: true, value: VALUE });
});

test("a repository whose layout cannot be read stops resolution before any program runs", async () => {
  const outside = await fakeOp(join(root, "tools", "op"));
  const broken: Record<string, () => Promise<string>> = {
    "a .git file that is not a pointer": async () => {
      const project = join(root, "a", "project");
      await mkdir(project, { recursive: true });
      await writeFile(join(root, "a", ".git"), "not a git pointer\n");
      return project;
    },
    "a .git file that points nowhere": async () => {
      const project = join(root, "b");
      await mkdir(project, { recursive: true });
      await writeFile(join(project, ".git"), `gitdir: ${root}/missing\n`);
      return project;
    },
    "a worktree entry without its record": async () => {
      const repo = await repository("c");
      await mkdir(join(repo, ".git", "worktrees", "stray"), {
        recursive: true,
      });
      return repo;
    },
    "a commondir that points nowhere": async () => {
      const repo = await repository("d");
      await writeFile(join(repo, ".git", "commondir"), "../missing\n");
      return repo;
    },
    "a .git link that points nowhere": async () => {
      const project = join(root, "e");
      await mkdir(project, { recursive: true });
      await symlink(join(root, "missing-git"), join(project, ".git"));
      return project;
    },
    "a .git file that points at a file": async () => {
      const project = join(root, "f");
      await mkdir(project, { recursive: true });
      await writeFile(join(root, "f-not-a-directory"), "x\n");
      await writeFile(
        join(project, ".git"),
        `gitdir: ${root}/f-not-a-directory\n`
      );
      return project;
    },
    "a commondir that points at a file": async () => {
      const repo = await repository("g");
      await writeFile(join(repo, ".git", "commondir"), "HEAD\n");
      return repo;
    },
    "a git directory outside its checkout whose config names no checkout":
      async () => {
        // Neither a bare repository nor one that records where its files are.
        const repo = await repository("h");
        const linked = join(root, "h-linked");
        await git(repo, ["worktree", "add", "--quiet", "-b", "h", linked]);
        await rename(join(repo, ".git"), join(root, "h-git-data"));
        await writeFile(
          join(linked, ".git"),
          `gitdir: ${root}/h-git-data/worktrees/h-linked\n`
        );
        return linked;
      },
    "a broken repository above a sound one": async () => {
      const outer = join(root, "i");
      await mkdir(outer, { recursive: true });
      await writeFile(join(outer, ".git"), "not a git pointer\n");
      return await repository("i/inner");
    },
  };
  for (const [name, make] of Object.entries(broken)) {
    const project = await make();
    expect(
      await secretSourceForbiddenRoots({ projectRoot: project }),
      name
    ).toBe("unknown");
    const result = await resolveWith(project, outside);
    expect(result.ok, name).toBe(false);
    if (!result.ok) {
      expect(result.error).toBeInstanceOf(ProjectEnvSourceFailedError);
      expect(result.error).toMatchObject({
        code: "E_ENV_SOURCE_UNAVAILABLE",
        failure: "repository_unknown",
      });
      expect(String((result.error as Error).message)).not.toContain(
        "synthetic-vault"
      );
    }
  }
  expect(await ranOp()).toBe(false);
});

test("a nested repository or a submodule does not hide the repository around it", async () => {
  const outer = await repository("outer");
  const planted = await fakeOp(join(outer, "bin", "op"));

  // A separate repository inside the outer one.
  const nested = await repository("outer/packages/app");
  const nestedRoots = await secretSourceForbiddenRoots({ projectRoot: nested });
  expect(nestedRoots).toContain(nested);
  expect(nestedRoots).toContain(outer);
  expect((await resolveWith(nested, planted)).ok).toBe(false);

  // A submodule: its `.git` is a file that points into the outer `.git`,
  // and its own config records where its files are.
  const source = await repository("library");
  const add = await runFixtureGit({
    args: [
      "-c",
      "protocol.file.allow=always",
      "submodule",
      "add",
      "--quiet",
      source,
      "vendor/library",
    ],
    cwd: outer,
  });
  expect(add.exitCode).toBe(0);
  const submodule = join(outer, "vendor", "library");
  expect(
    (await readFile(join(submodule, ".git"), "utf8")).startsWith("gitdir: ")
  ).toBe(true);
  const submoduleRoots = await secretSourceForbiddenRoots({
    projectRoot: submodule,
  });
  expect(submoduleRoots).not.toBe("unknown");
  expect(submoduleRoots).toContain(submodule);
  expect(submoduleRoots).toContain(outer);
  expect((await resolveWith(submodule, planted)).ok).toBe(false);
  expect(await ranOp()).toBe(false);
});

test("a git directory kept somewhere else does not hide the main checkout", async () => {
  // Moved and linked back: `.git` in the main checkout is a link.
  const linkedBack = await repository("moved");
  const sibling = join(root, "moved-sibling");
  await git(linkedBack, ["worktree", "add", "--quiet", "-b", "s", sibling]);
  await mkdir(join(root, "storage"));
  await rename(join(linkedBack, ".git"), join(root, "storage", "git-data"));
  await symlink(join(root, "storage", "git-data"), join(linkedBack, ".git"));
  for (const projectRoot of [linkedBack, sibling]) {
    const roots = await secretSourceForbiddenRoots({ projectRoot });
    expect(roots).toContain(linkedBack);
    expect(roots).toContain(sibling);
  }
  const inMain = await fakeOp(join(linkedBack, "bin", "op"));
  expect((await resolveWith(sibling, inMain)).ok).toBe(false);

  // Created apart from its files: the config records where they are.
  const apart = join(root, "apart");
  await mkdir(apart);
  await git(apart, [
    "init",
    "--quiet",
    "-b",
    "main",
    `--separate-git-dir=${join(root, "storage", "apart-git")}`,
  ]);
  await writeFile(join(apart, "README"), "fixture\n");
  await git(apart, ["add", "README"]);
  await git(apart, ["commit", "--quiet", "-m", "fixture"]);
  const apartSibling = join(root, "apart-sibling");
  await git(apart, ["worktree", "add", "--quiet", "-b", "a", apartSibling]);
  // From the main checkout everything is known.
  const fromMain = await secretSourceForbiddenRoots({ projectRoot: apart });
  expect(fromMain).toContain(apart);
  expect(fromMain).toContain(apartSibling);
  // From the linked one, git records nowhere which directory the main
  // checkout is, so it cannot be ruled out and nothing is resolved.
  expect(await secretSourceForbiddenRoots({ projectRoot: apartSibling })).toBe(
    "unknown"
  );
  const inApart = await fakeOp(join(apart, "bin", "op"));
  const outside = await fakeOp(join(root, "tools", "op"));
  for (const op of [inApart, outside]) {
    const result = await resolveWith(apartSibling, op);
    expect(result.ok).toBe(false);
    if (!result.ok) {
      expect(result.error).toMatchObject({ failure: "repository_unknown" });
    }
  }
  expect(await ranOp()).toBe(false);
});

/**
 * A repository whose git directory was moved to `gitDirectory`, away from its
 * main checkout, with one linked worktree whose pointer follows the move. From
 * the linked worktree only the repository's config can say where `main` is.
 */
async function movedRepository(name: string, gitDirectory: string) {
  const main = await repository(name);
  const linked = join(root, `${name}-linked`);
  await git(main, ["worktree", "add", "--quiet", "-b", name, linked]);
  await mkdir(join(gitDirectory, ".."), { recursive: true });
  await rename(join(main, ".git"), gitDirectory);
  await writeFile(
    join(linked, ".git"),
    `gitdir: ${gitDirectory}/worktrees/${name}-linked\n`
  );
  return { main, linked, config: join(gitDirectory, "config") };
}

test("the repository's own config says where a main checkout kept apart is", async () => {
  const { main, linked, config } = await movedRepository(
    "configured",
    join(root, "configured-git-data")
  );
  const original = await readFile(config, "utf8");
  const planted = await fakeOp(join(main, "bin", "op"));
  const decoy = join(root, "decoy");
  await mkdir(decoy);

  // A plain setting is read. A `[core "name"]` subsection is another
  // section and changes nothing, wherever it appears.
  for (const text of [
    `${original}[core]\n\tworktree = ${main}\n`,
    `${original}[core]\n\tworktree = ${main}\n[core "other"]\n\tworktree = ${decoy}\n`,
    `[core "other"]\n\tworktree = ${decoy}\n${original}[core]\r\n\tWorkTree = ${main}\r\n`,
  ]) {
    await writeFile(config, text);
    const roots = await secretSourceForbiddenRoots({ projectRoot: linked });
    expect(roots).toContain(main);
    expect(roots).not.toContain(decoy);
    expect((await resolveWith(linked, planted)).ok).toBe(false);
  }

  // A value this reader would not read exactly as git does is not guessed
  // at: the layout is unknown and nothing is resolved.
  const outside = await fakeOp(join(root, "tools", "op"));
  for (const text of [
    `${original}[core]\n\tworktree = ${main} # where the files are\n`,
    `${original}[core]\n\tworktree = ${main} ; where the files are\n`,
    `${original}[core]\n\tworktree = "${main}"\n`,
    `${original}[core]\n\tworktree\n`,
    `${original}[core]\n\tworktree =\n`,
    `${original}[core]\n\tbare = maybe\n`,
    `${original}[other]\n\tvalue = one \\\n[core]\n\tworktree = ${decoy}\n`,
    `${original}[include]\n\tpath = elsewhere\n`,
    `${original}[core] ; trailing\n\tworktree = ${main}\n`,
  ]) {
    await writeFile(config, text);
    expect(await secretSourceForbiddenRoots({ projectRoot: linked })).toBe(
      "unknown"
    );
    for (const op of [planted, outside]) {
      expect((await resolveWith(linked, op)).ok).toBe(false);
    }
  }
  expect(await ranOp()).toBe(false);
});

test("a configured main checkout counts even when the git directory is named .git", async () => {
  // Git honours `core.worktree` here too; the name of the directory alone
  // would point at the wrong place.
  const { main, linked, config } = await movedRepository(
    "named",
    join(root, "metadata", ".git")
  );
  await writeFile(
    config,
    `${await readFile(config, "utf8")}[core]\n\tworktree = ${main}\n`
  );
  const roots = await secretSourceForbiddenRoots({ projectRoot: linked });
  expect(roots).toContain(main);
  expect(roots).toContain(join(root, "metadata"));
  const planted = await fakeOp(join(main, "bin", "op"));
  expect((await resolveWith(linked, planted)).ok).toBe(false);
  expect(await ranOp()).toBe(false);
});

test("a checkout location in git's per-worktree config counts too", async () => {
  // With `extensions.worktreeConfig`, git reads `config.worktree` after
  // `config`. The main checkout's location can live only there.
  const { main, linked, config } = await movedRepository(
    "perworktree",
    join(root, "perworktree-meta", ".git")
  );
  const gitDirectory = join(root, "perworktree-meta", ".git");
  await writeFile(
    config,
    `${await readFile(config, "utf8")}[extensions]\n\tworktreeConfig = true\n`
  );
  await writeFile(
    join(gitDirectory, "config.worktree"),
    `[core]\n\tworktree = ${main}\n`
  );
  const planted = await fakeOp(join(main, "bin", "op"));
  const roots = await secretSourceForbiddenRoots({ projectRoot: linked });
  expect(roots).toContain(main);
  expect((await resolveWith(linked, planted)).ok).toBe(false);

  // A linked worktree's own per-worktree config can move its files as well.
  const elsewhere = join(root, "perworktree-elsewhere");
  await mkdir(elsewhere);
  await writeFile(
    join(gitDirectory, "worktrees", "perworktree-linked", "config.worktree"),
    `[core]\n\tworktree = ${elsewhere}\n`
  );
  expect(await secretSourceForbiddenRoots({ projectRoot: linked })).toContain(
    elsewhere
  );
  const inElsewhere = await fakeOp(join(elsewhere, "op"));
  expect((await resolveWith(linked, inElsewhere)).ok).toBe(false);

  // One that cannot be read exactly is not guessed at.
  await writeFile(
    join(gitDirectory, "config.worktree"),
    `[core]\n\tworktree = ${main} # note\n`
  );
  expect(await secretSourceForbiddenRoots({ projectRoot: linked })).toBe(
    "unknown"
  );
  expect(await ranOp()).toBe(false);
});

test("a per-worktree config that git ignores cannot make a repository count as bare", async () => {
  // The main checkout is recorded nowhere, and the shared config says the
  // repository is not bare. A leftover `config.worktree` says it is, but the
  // extension that makes git read that file is off.
  const gitDirectory = join(root, "leftover-git-data");
  const { main, linked, config } = await movedRepository(
    "leftover",
    gitDirectory
  );
  const original = await readFile(config, "utf8");
  expect(original).toContain("bare = false");
  await writeFile(
    join(gitDirectory, "config.worktree"),
    "[core]\n\tbare = true\n"
  );
  const planted = await fakeOp(join(main, "bin", "op"));
  const outside = await fakeOp(join(root, "tools", "op"));
  for (const text of [
    original,
    `${original}[extensions]\n\tworktreeConfig = false\n`,
    `${original}[extensions "other"]\n\tworktreeConfig = true\n`,
  ]) {
    await writeFile(config, text);
    expect(await secretSourceForbiddenRoots({ projectRoot: linked })).toBe(
      "unknown"
    );
    for (const op of [planted, outside]) {
      expect((await resolveWith(linked, op)).ok).toBe(false);
    }
  }
  expect(await ranOp()).toBe(false);

  // With the extension on, git reads the file, and so does Hack: the
  // repository is bare, has no main checkout, and resolution goes ahead.
  await writeFile(config, `${original}[extensions]\n\tworktreeConfig = true\n`);
  expect(await secretSourceForbiddenRoots({ projectRoot: linked })).not.toBe(
    "unknown"
  );
  expect(await resolveWith(linked, outside)).toEqual({
    ok: true,
    value: VALUE,
  });
});

test("a sparse checkout, which turns per-worktree config on, still resolves", async () => {
  const repo = await repository("sparse");
  await git(repo, ["sparse-checkout", "init", "--cone"]);
  expect(await Bun.file(join(repo, ".git", "config.worktree")).exists()).toBe(
    true
  );
  const roots = await secretSourceForbiddenRoots({ projectRoot: repo });
  expect(roots).not.toBe("unknown");
  const outside = await fakeOp(join(root, "tools", "op"));
  expect(await resolveWith(repo, outside)).toEqual({ ok: true, value: VALUE });
});

test("a bare repository has no main checkout and its worktrees still count", async () => {
  const origin = await repository("origin");
  const bare = join(root, "bare.git");
  await git(root, ["clone", "--quiet", "--bare", origin, bare]);
  const first = join(root, "bare-first");
  const second = join(root, "bare-second");
  await git(bare, ["worktree", "add", "--quiet", "-b", "first", first]);
  await git(bare, ["worktree", "add", "--quiet", "-b", "second", second]);
  const roots = await secretSourceForbiddenRoots({ projectRoot: first });
  expect(roots).not.toBe("unknown");
  expect(roots).toContain(first);
  expect(roots).toContain(second);
  const planted = await fakeOp(join(second, "bin", "op"));
  expect((await resolveWith(first, planted)).ok).toBe(false);
  expect(await ranOp()).toBe(false);
  const outside = await fakeOp(join(root, "tools", "op"));
  expect(await resolveWith(first, outside)).toEqual({ ok: true, value: VALUE });
});

test("finding the checkouts never runs a git program", async () => {
  const repo = await repository("repo");
  const linked = join(root, "linked");
  await git(repo, ["worktree", "add", "--quiet", "-b", "linked", linked]);
  // A `git` the repository supplies, first on PATH.
  const record = join(root, "git-ran");
  await mkdir(join(repo, "bin"), { recursive: true });
  await writeFile(
    join(repo, "bin", "git"),
    `#!/bin/sh\nprintf ran >> "${record}"\nexit 0\n`
  );
  await chmod(join(repo, "bin", "git"), 0o755);
  const saved = process.env.PATH;
  process.env.PATH = `${join(repo, "bin")}:${saved ?? ""}`;
  try {
    const roots = await secretSourceForbiddenRoots({ projectRoot: linked });
    expect(roots).toContain(repo);
    expect(roots).toContain(linked);
    const outside = await fakeOp(join(root, "tools", "op"));
    expect(await resolveWith(linked, outside)).toEqual({
      ok: true,
      value: VALUE,
    });
  } finally {
    process.env.PATH = saved;
  }
  expect(await Bun.file(record).exists()).toBe(false);
  expect(await readFile(calls, "utf8")).toContain("tools/op");
});
