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
