import { afterEach, beforeEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { acquireNativeGlobalDomain } from "../src/lib/native-routing-inputs.ts";
import { resolveVerifiedNativeBranch } from "../src/lib/worktree-local-config.ts";
import { restoreEnv } from "./helpers/env.ts";
import { fixtureGitEnv } from "./helpers/fixture-git.ts";

const KEYS = [
  "PATH",
  "HACK_HOME",
  "HACK_GLOBAL_CONFIG_PATH",
  "CI",
  "HACK_EXECUTION_MODE",
  "GIT_DIR",
  "GIT_WORK_TREE",
  "GIT_COMMON_DIR",
] as const;
const SENTINEL = "private-routing-sentinel";
let root: string;
let saved: Record<string, string | undefined>;
beforeEach(async () => {
  saved = Object.fromEntries(KEYS.map((key) => [key, process.env[key]]));
  for (const key of KEYS) {
    if (key !== "PATH") {
      Reflect.deleteProperty(process.env, key);
    }
  }
  root = await realpath(
    await mkdtemp(join(tmpdir(), "native-routing-inputs-"))
  );
  process.env.HACK_HOME = join(root, "home");
});
afterEach(async () => {
  for (const key of KEYS) {
    restoreEnv(key, saved[key]);
  }
  await rm(root, { recursive: true, force: true });
});
async function failure(operation: Promise<unknown>, code = "E_CONFIG_INPUT") {
  const error: unknown = await operation.catch((value: unknown) => value);
  expect(error).toMatchObject({ code });
  expect(String(error)).not.toContain(SENTINEL);
  expect(String(error)).not.toContain(root);
  expect(error).not.toHaveProperty("cause");
}
/**
 * HACK-2932: a global policy refusal names its cause and the configured path,
 * and still never file contents or the system error.
 */
async function policyFailure(opts: {
  readonly path: string;
  readonly cause: string;
}) {
  const error: unknown = await acquireNativeGlobalDomain().catch(
    (value: unknown) => value
  );
  expect(error).toMatchObject({ code: "E_CONFIG_INPUT" });
  expect(error).not.toHaveProperty("cause");
  const text = String(error);
  const quoted = JSON.stringify(opts.path);
  expect(text).toContain(
    `Cannot read the global Hack configuration at ${quoted} for native routing: ${opts.cause}`
  );
  expect(text.replaceAll(quoted, "")).not.toContain(SENTINEL);
  expect(text.replaceAll(quoted, "")).not.toContain(root);
  // One line, whatever the path holds.
  expect(text).not.toContain("\n");
}
const FILE_CAUSE =
  "it must be a regular readable file of at most 1048576 bytes";
const CONTENT_CAUSE =
  "it must be a JSON object, and default_domain must be a string when set; values omitted.";
async function policy(text: string | Uint8Array) {
  await mkdir(join(root, "home"), { recursive: true });
  const path = join(root, "home/hack.config.json");
  await writeFile(path, text);
  return path;
}
async function git(cwd: string, args: readonly string[]) {
  const child = Bun.spawn(["git", "-C", cwd, ...args], {
    env: fixtureGitEnv(),
    stdin: "ignore",
    stdout: "ignore",
    stderr: "ignore",
  });
  expect(await child.exited).toBe(0);
}
async function linked(branch = "feature/api") {
  const primary = join(root, "primary");
  await mkdir(primary);
  await git(primary, ["init", "--quiet", "-b", "main"]);
  await git(primary, [
    "-c",
    "user.name=Fixture",
    "-c",
    "user.email=fixture@example.invalid",
    "-c",
    "commit.gpgsign=false",
    "commit",
    "--allow-empty",
    "--quiet",
    "-m",
    "fixture",
  ]);
  const checkout = join(root, "checkout");
  await git(primary, ["worktree", "add", "--quiet", "-b", branch, checkout]);
  return { primary, checkout };
}
const branch = (projectRoot: string, autoBranch = true) =>
  resolveVerifiedNativeBranch({ projectRoot, autoBranch });

test("global absence and unrelated policy return only an optional domain scalar", async () => {
  expect(await acquireNativeGlobalDomain()).toBeUndefined();
  await policy(JSON.stringify({ unrelated: { secret: SENTINEL } }));
  expect(await acquireNativeGlobalDomain()).toBeUndefined();
  await policy(
    JSON.stringify({
      default_domain: "EXAMPLE.invalid",
      unrelated: { secret: SENTINEL },
    })
  );
  expect(await acquireNativeGlobalDomain()).toBe("EXAMPLE.invalid");
  // Syntax and canonicalization belong to Rust, not the acquisition adapter.
  await policy(JSON.stringify({ default_domain: "not/a/domain" }));
  expect(await acquireNativeGlobalDomain()).toBe("not/a/domain");
});

test("explicit global path uses the same strict metadata-only read", async () => {
  const path = join(root, "custom.json");
  await writeFile(path, JSON.stringify({ default_domain: "custom.invalid" }));
  process.env.HACK_GLOBAL_CONFIG_PATH = path;
  expect(await acquireNativeGlobalDomain()).toBe("custom.invalid");
});

for (const kind of [
  "malformed",
  "array",
  "null",
  "wrong-type",
  "unreadable",
  "oversized",
  "directory",
  "symlink",
  "dangling",
  "utf8",
]) {
  test(`global ${kind} is a redacted failure rather than absent policy`, async () => {
    const path = await policy("{}");
    if (kind === "malformed") {
      await writeFile(path, `{"secret":${SENTINEL}`);
    }
    if (kind === "array") {
      await writeFile(path, "[]");
    }
    if (kind === "null") {
      await writeFile(path, "null");
    }
    if (kind === "wrong-type") {
      await writeFile(
        path,
        JSON.stringify({ default_domain: { secret: SENTINEL } })
      );
    }
    if (kind === "unreadable") {
      await chmod(path, 0);
    }
    if (kind === "oversized") {
      await writeFile(path, " ".repeat(1024 * 1024 + 1));
    }
    if (kind === "utf8") {
      await writeFile(path, new Uint8Array([0xff]));
    }
    if (["directory", "symlink", "dangling"].includes(kind)) {
      await rm(path);
      if (kind === "directory") {
        await mkdir(path);
      } else {
        const target = join(root, SENTINEL);
        if (kind === "symlink") {
          await writeFile(target, "{}");
        }
        await symlink(target, path);
      }
    }
    await policyFailure({
      path,
      cause: [
        "unreadable",
        "oversized",
        "directory",
        "symlink",
        "dangling",
      ].includes(kind)
        ? FILE_CAUSE
        : CONTENT_CAUSE,
    });
  });
}

test("HACK-2932: a global directory behind a symbolic link is read, with and without a policy file", async () => {
  await mkdir(join(root, "target"));
  await symlink(join(root, "target"), join(root, "home"));
  // No global file at all: absent policy, not a refusal.
  expect(await acquireNativeGlobalDomain()).toBeUndefined();
  await writeFile(
    join(root, "target/hack.config.json"),
    JSON.stringify({ default_domain: "linked.invalid" })
  );
  expect(await acquireNativeGlobalDomain()).toBe("linked.invalid");
  // An explicit path through the link, and a link higher up the path.
  process.env.HACK_GLOBAL_CONFIG_PATH = join(root, "home/hack.config.json");
  expect(await acquireNativeGlobalDomain()).toBe("linked.invalid");
  await mkdir(join(root, "real/nested"), { recursive: true });
  await symlink(join(root, "real"), join(root, "outer"));
  process.env.HACK_GLOBAL_CONFIG_PATH = join(root, "outer/nested/policy.json");
  expect(await acquireNativeGlobalDomain()).toBeUndefined();
  await writeFile(
    join(root, "real/nested/policy.json"),
    JSON.stringify({ default_domain: "outer.invalid" })
  );
  expect(await acquireNativeGlobalDomain()).toBe("outer.invalid");
  // A global directory that does not exist yet under a linked parent.
  process.env.HACK_GLOBAL_CONFIG_PATH = join(root, "outer/missing/policy.json");
  expect(await acquireNativeGlobalDomain()).toBeUndefined();
});

test("HACK-2932: a linked policy file, a file as parent and a dangling parent link still refuse by cause", async () => {
  // The file name is never resolved, even behind a linked directory.
  await mkdir(join(root, "target"));
  await symlink(join(root, "target"), join(root, "home"));
  await writeFile(join(root, "target/real.json"), "{}");
  await symlink(
    join(root, "target/real.json"),
    join(root, "target/hack.config.json")
  );
  await policyFailure({
    path: join(root, "home/hack.config.json"),
    cause: FILE_CAUSE,
  });
  // A parent that is a file, or a link to nothing, is not a directory.
  await writeFile(join(root, "plain"), "{}");
  await symlink(join(root, SENTINEL), join(root, "dangling"));
  for (const parent of ["plain", "plain/nested", "dangling"]) {
    process.env.HACK_GLOBAL_CONFIG_PATH = join(root, parent, "policy.json");
    await policyFailure({
      path: join(root, parent, "policy.json"),
      cause: FILE_CAUSE,
    });
  }
});

test("HACK-2932: a path with control characters is printed escaped on one line", async () => {
  await writeFile(join(root, "plain"), "{}");
  const path = join(root, "plain/\nERROR: forged\u001b[2J/policy.json");
  process.env.HACK_GLOBAL_CONFIG_PATH = path;
  await policyFailure({ path, cause: FILE_CAUSE });
  const error: unknown = await acquireNativeGlobalDomain().catch(
    (value: unknown) => value
  );
  expect(String(error)).not.toContain("\u001b");
});

test("HACK-2932: a global path that cannot be determined refuses closed, and cancellation still wins", async () => {
  // A relative HACK_HOME makes the path resolver itself throw.
  process.env.HACK_HOME = "relative-policy-home";
  const error: unknown = await acquireNativeGlobalDomain().catch(
    (value: unknown) => value
  );
  expect(error).toMatchObject({ code: "E_CONFIG_INPUT" });
  expect(String(error)).toContain(
    "Cannot read the global Hack configuration for native routing: the file or a directory on its path could not be inspected"
  );
  expect(String(error)).not.toContain("relative-policy-home");
  await failure(
    acquireNativeGlobalDomain({ signal: AbortSignal.abort(SENTINEL) }),
    "E_COMPILER_CANCELLED"
  );
});

test("cancellation refuses without values", async () => {
  await failure(
    acquireNativeGlobalDomain({ signal: AbortSignal.abort(SENTINEL) }),
    "E_COMPILER_CANCELLED"
  );
});

test("namespace is linked-only and uses stable sanitization while ignoring caller Git redirection", async () => {
  const { primary, checkout } = await linked();
  expect(await branch(primary)).toBeUndefined();
  expect(await branch(root)).toBeUndefined();
  expect(await branch(checkout)).toBe("feature-api");
  process.env.GIT_DIR = join(root, SENTINEL);
  process.env.GIT_WORK_TREE = join(root, SENTINEL);
  process.env.GIT_COMMON_DIR = join(root, SENTINEL);
  expect(await branch(checkout)).toBe("feature-api");
  await mkdir(join(checkout, "nested"));
  expect(await branch(join(checkout, "nested"))).toBeUndefined();
});

test("colliding worktree branches follow the existing raw-name hash suffix convention", async () => {
  const { primary, checkout } = await linked();
  const other = join(root, "other");
  await git(primary, [
    "worktree",
    "add",
    "--quiet",
    "-b",
    "feature-api",
    other,
  ]);
  const hash = (name: string) =>
    new Bun.CryptoHasher("sha1").update(name).digest("hex").slice(0, 4);
  expect(await branch(checkout)).toBe(`feature-api-${hash("feature/api")}`);
  expect(await branch(other)).toBe(`feature-api-${hash("feature-api")}`);
});

test("auto_branch optout and runner exclusions avoid unsafe linkage inspection", async () => {
  const { checkout } = await linked();
  await writeFile(join(checkout, ".git"), `gitdir: ${SENTINEL}`);
  expect(await branch(checkout, false)).toBeUndefined();
  process.env.CI = "true";
  expect(await branch(checkout)).toBeUndefined();
  Reflect.deleteProperty(process.env, "CI");
  process.env.HACK_EXECUTION_MODE = "slim";
  expect(await branch(checkout)).toBeUndefined();
});

test("linked detached, oversized branch and redirected root refuse rather than share base", async () => {
  const { checkout } = await linked();
  await git(checkout, ["checkout", "--quiet", "--detach"]);
  await failure(branch(checkout), "E_CONFIG_INVALID");
  await git(checkout, ["checkout", "--quiet", "-b", "a".repeat(64)]);
  await failure(branch(checkout), "E_CONFIG_INVALID");
  const redirect = join(root, "redirect");
  await symlink(checkout, redirect);
  await failure(branch(redirect), "E_CONFIG_INVALID");
  await failure(
    resolveVerifiedNativeBranch({
      projectRoot: checkout,
      autoBranch: true,
      signal: AbortSignal.abort(SENTINEL),
    }),
    "E_COMPILER_CANCELLED"
  );
});

test("branch generation changing during repeated inspection refuses instead of returning a stale namespace", async () => {
  const { checkout } = await linked();
  const actualGit = Bun.which("git");
  if (!actualGit) {
    throw new Error("Git fixture executable missing");
  }
  const bin = join(root, "bin");
  const count = join(root, "inspections");
  await mkdir(bin);
  const wrapper = join(bin, "git");
  await writeFile(
    wrapper,
    `#!${process.execPath}
const args=process.argv.slice(2);
if(args.includes('symbolic-ref')) {
 const path=${JSON.stringify(count)};
 const prior=await Bun.file(path).exists()?Number(await Bun.file(path).text()):0;
 await Bun.write(path,String(prior+1));
 if(prior===1) { const change=Bun.spawn([${JSON.stringify(actualGit)},'-C',${JSON.stringify(checkout)},'branch','-m','changed-branch'],{stdout:'ignore',stderr:'ignore'}); if(await change.exited!==0) process.exit(2); }
}
const child=Bun.spawn([${JSON.stringify(actualGit)},...args],{stdin:'ignore',stdout:'inherit',stderr:'ignore'});process.exit(await child.exited);
`
  );
  await chmod(wrapper, 0o700);
  process.env.PATH = bin;
  await failure(branch(checkout), "E_CONFIG_INVALID");
  expect(await Bun.file(count).text()).toBe("2");
});
