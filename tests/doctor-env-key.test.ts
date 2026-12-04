import { afterEach, describe, expect, test } from "bun:test";
import { randomBytes } from "node:crypto";
import {
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  buildDoctorJsonData,
  envKeyCheckResult,
} from "../src/commands/doctor.ts";
import {
  classifyEnvKeyText,
  ENV_KEY_PUBLIC_WALK_MAX_DIRECTORIES,
  type EnvKeyCandidate,
  type EnvKeyInspection,
  findNestedPublicArtifactDirs,
  gitIsLocalKeyIgnored,
  gitListTrackedKeyPaths,
  type InspectEnvKeyOptions,
  inspectProjectEnvKey,
  retiredKeyCopyCommand,
  symlinkKeyRepairCommand,
} from "../src/lib/doctor-env-key.ts";
import { fixtureGitEnv } from "./helpers/fixture-git.ts";

const KEY_FILE = ".hack.secret.key";
const uid = typeof process.getuid === "function" ? process.getuid() : null;
const roots: string[] = [];

afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

async function tempProject(): Promise<string> {
  const root = await mkdtemp(join(tmpdir(), "hack-env-key-"));
  roots.push(root);
  return root;
}

function generatedKey(): string {
  return randomBytes(32).toString("base64url");
}

async function writeKey(opts: {
  readonly path: string;
  readonly text: string;
  readonly mode: number;
}): Promise<void> {
  await writeFile(opts.path, `${opts.text}\n`, { mode: opts.mode });
  await chmod(opts.path, opts.mode);
}

function localCandidate(root: string): EnvKeyCandidate {
  return { role: "local", path: join(root, KEY_FILE) };
}

async function inspect(
  root: string,
  overrides: Partial<InspectEnvKeyOptions> = {}
): Promise<EnvKeyInspection> {
  return await inspectProjectEnvKey({
    projectRoot: root,
    candidates: [localCandidate(root)],
    env: {},
    uid,
    listTrackedKeyPaths: async () => [],
    isLocalKeyIgnored: async () => true,
    ...overrides,
  });
}

function codes(inspection: EnvKeyInspection): readonly string[] {
  return inspection.findings.map((finding) => finding.code);
}

/** Serialized doctor output (human message plus JSON) for leak assertions. */
function serialized(inspection: EnvKeyInspection): string {
  const check = envKeyCheckResult(inspection);
  return `${check.message}\n${JSON.stringify(
    buildDoctorJsonData({ results: [{ ...check, durationMs: 0 }] })
  )}`;
}

function expectValueFree(opts: {
  readonly output: string;
  readonly root: string;
  readonly secrets: readonly string[];
}): void {
  expect(opts.output).not.toContain(opts.root);
  for (const secret of opts.secrets) {
    expect(opts.output).not.toContain(secret);
  }
}

describe("env key doctor diagnostic", () => {
  test("the key format is reported for v2, legacy and typed keys, without key bytes", async () => {
    const v2 = `hack-env-key-v2:${generatedKey()}`;
    for (const [text, format, phrase] of [
      [v2, "v2", "key format: v2"],
      [generatedKey(), "legacy", "key format: legacy (secrets use the v1"],
      [
        "a typed passphrase that is long enough to pass the length check",
        "legacy-typed",
        "key format: legacy text",
      ],
    ] as const) {
      const root = await tempProject();
      await writeKey({ path: join(root, KEY_FILE), text, mode: 0o600 });
      const inspection = await inspect(root);
      expect(inspection.keyFormat).toBe(format);
      const output = serialized(inspection);
      expect(output).toContain(phrase);
      expectValueFree({ output, root, secrets: [text, text.slice(-43)] });
    }
    // A v2 key is not judged by the legacy length and entropy heuristics.
    const root = await tempProject();
    await writeKey({ path: join(root, KEY_FILE), text: v2, mode: 0o600 });
    expect(codes(await inspect(root))).toEqual(["env-key-ok"]);
  });

  test("the reported format follows key discovery: an empty file is skipped, a refused one stops it", async () => {
    const root = await tempProject();
    const shared = join(root, "shared.key");
    const v2 = `hack-env-key-v2:${generatedKey()}`;
    await writeKey({ path: shared, text: v2, mode: 0o600 });
    const candidates = [
      localCandidate(root),
      { role: "shared" as const, path: shared },
    ];
    // An empty checkout key is skipped, so the shared key is the one in use.
    await writeKey({ path: join(root, KEY_FILE), text: "\n", mode: 0o600 });
    expect((await inspect(root, { candidates })).keyFormat).toBe("v2");
    // A symlinked checkout key is refused, and discovery does not fall
    // through to the shared key.
    await rm(join(root, KEY_FILE));
    await symlink(shared, join(root, KEY_FILE));
    expect((await inspect(root, { candidates })).keyFormat).toBeNull();
    // A usable checkout key wins over the shared one and over the variable.
    await rm(join(root, KEY_FILE));
    await writeKey({
      path: join(root, KEY_FILE),
      text: generatedKey(),
      mode: 0o600,
    });
    expect(
      (
        await inspect(root, {
          candidates,
          env: { HACK_ENV_SECRET_KEY: v2 },
        })
      ).keyFormat
    ).toBe("legacy");
  });

  test("an empty key file does not hide a malformed key in HACK_ENV_SECRET_KEY", async () => {
    const root = await tempProject();
    await writeKey({ path: join(root, KEY_FILE), text: "\n", mode: 0o600 });
    const text = `hack-env-key-v2:${generatedKey().slice(0, 20)}`;
    const inspection = await inspect(root, {
      env: { HACK_ENV_SECRET_KEY: text },
    });
    expect(inspection.status).toBe("error");
    expect(codes(inspection)).toContain("env-key-malformed-v2");
    expect(inspection.keyFormat).toBeNull();
    expectValueFree({
      output: serialized(inspection),
      root,
      secrets: [text, text.slice(-20)],
    });
  });

  test("a malformed v2 key is an error and reports no format", async () => {
    const root = await tempProject();
    const text = `hack-env-key-v2:${generatedKey().slice(0, 20)}`;
    await writeKey({ path: join(root, KEY_FILE), text, mode: 0o600 });
    const inspection = await inspect(root);
    expect(inspection.status).toBe("error");
    expect(codes(inspection)).toEqual(["env-key-malformed-v2"]);
    expect(inspection.keyFormat).toBeNull();
    expectValueFree({
      output: serialized(inspection),
      root,
      secrets: [text, text.slice(-20)],
    });
  });

  test("the format of HACK_ENV_SECRET_KEY is reported when no key file exists", async () => {
    const root = await tempProject();
    const v2 = `hack-env-key-v2:${generatedKey()}`;
    const inspection = await inspect(root, {
      env: { HACK_ENV_SECRET_KEY: v2 },
    });
    expect(inspection.keyFormat).toBe("v2");
    expect(codes(inspection)).toEqual(["env-key-ok"]);
    expect((await inspect(root)).keyFormat).toBeNull();
  });

  test("a private generated key reports env-key-ok without key bytes", async () => {
    const root = await tempProject();
    const key = generatedKey();
    await writeKey({ path: join(root, KEY_FILE), text: key, mode: 0o600 });

    const inspection = await inspect(root);

    expect(inspection.status).toBe("ok");
    expect(codes(inspection)).toEqual(["env-key-ok"]);
    expectValueFree({
      output: serialized(inspection),
      root,
      secrets: [key],
    });
  });

  test("negative control: a 0644 key reports weak permissions", async () => {
    const root = await tempProject();
    const key = generatedKey();
    await writeKey({ path: join(root, KEY_FILE), text: key, mode: 0o644 });

    const inspection = await inspect(root);

    expect(inspection.status).toBe("warn");
    expect(codes(inspection)).toEqual(["env-key-weak-permissions"]);
    expect(inspection.findings[0]).toEqual({
      code: "env-key-weak-permissions",
      status: "warn",
      subject: KEY_FILE,
      remedy: `chmod 600 ${KEY_FILE}`,
    });
    expectValueFree({ output: serialized(inspection), root, secrets: [key] });
  });

  test("negative control: a symlinked key reports symlink and is not followed", async () => {
    const root = await tempProject();
    const target = join(root, "elsewhere.key");
    // A weak target would add a strength finding if the link were followed.
    await writeKey({ path: target, text: "short", mode: 0o600 });
    await symlink(target, join(root, KEY_FILE));

    const inspection = await inspect(root);

    expect(inspection.status).toBe("error");
    expect(codes(inspection)).toEqual(["env-key-symlink"]);
    // HACK-2165: no `.new` intermediate, which git could collect.
    expect(inspection.findings[0]?.remedy).toContain(
      symlinkKeyRepairCommand(KEY_FILE)
    );
    expect(inspection.findings[0]?.remedy).not.toContain(".new");
    expectValueFree({
      output: serialized(inspection),
      root,
      secrets: ["elsewhere.key"],
    });
  });

  test("a dangling symlink still reports symlink", async () => {
    const root = await tempProject();
    await symlink(join(root, "missing.key"), join(root, KEY_FILE));

    expect(codes(await inspect(root))).toEqual(["env-key-symlink"]);
  });

  test("a directory at the key path reports not-regular", async () => {
    const root = await tempProject();
    await mkdir(join(root, KEY_FILE));

    const inspection = await inspect(root);
    expect(inspection.status).toBe("error");
    expect(codes(inspection)).toEqual(["env-key-not-regular"]);
  });

  test("a short key reports wrong length and suggests rotation", async () => {
    const root = await tempProject();
    const key = "hunter2-hunter2";
    await writeKey({ path: join(root, KEY_FILE), text: key, mode: 0o600 });

    const inspection = await inspect(root);

    expect(codes(inspection)).toEqual(["env-key-wrong-length"]);
    // HACK-2165: the old key leaves the worktree (never a committable
    // `.old` sibling) and secrets are re-added without argv values.
    const remedy = inspection.findings[0]?.remedy ?? "";
    // A unique, private copy (mktemp), so a later rotation never overwrites
    // it, and the key is removed only after the copy is written.
    expect(remedy).toContain(
      `k="$(mktemp ~/.hack/retired-keys/hack-secret-key.XXXXXXXX)" && cat ${KEY_FILE} > "$k" && rm ${KEY_FILE}`
    );
    expect(remedy).toContain("--value-stdin");
    expect(remedy).not.toContain(".old");
    expect(remedy).not.toContain("KEY VALUE");
    expectValueFree({ output: serialized(inspection), root, secrets: [key] });
  });

  test("a whitespace-only key reports wrong length", async () => {
    const root = await tempProject();
    await writeKey({ path: join(root, KEY_FILE), text: "   ", mode: 0o600 });

    expect(codes(await inspect(root))).toEqual(["env-key-wrong-length"]);
  });

  test("a long repetitive key reports low entropy", async () => {
    const root = await tempProject();
    const key = "password".repeat(8);
    await writeKey({ path: join(root, KEY_FILE), text: key, mode: 0o600 });

    const inspection = await inspect(root);

    expect(codes(inspection)).toEqual(["env-key-low-entropy"]);
    expectValueFree({ output: serialized(inspection), root, secrets: [key] });
  });

  test("invalid UTF-8 key material reports unreadable", async () => {
    const root = await tempProject();
    const path = join(root, KEY_FILE);
    await writeFile(path, Buffer.from([0xff, 0xfe, 0xfd]), { mode: 0o600 });

    const inspection = await inspect(root);
    expect(inspection.status).toBe("error");
    expect(codes(inspection)).toEqual(["env-key-unreadable"]);
  });

  test.skipIf(uid === null)(
    "a key owned by another user reports wrong owner",
    async () => {
      const root = await tempProject();
      await writeKey({
        path: join(root, KEY_FILE),
        text: generatedKey(),
        mode: 0o600,
      });

      const inspection = await inspect(root, { uid: (uid ?? 0) + 1 });

      expect(codes(inspection)).toEqual(["env-key-wrong-owner"]);
      expect(inspection.findings[0]?.remedy).toBe(
        `sudo chown "$(id -u)" ${KEY_FILE}`
      );
    }
  );

  test("tracked key copies are errors with project-relative subjects only", async () => {
    const root = await tempProject();
    await writeKey({
      path: join(root, KEY_FILE),
      text: generatedKey(),
      mode: 0o600,
    });

    const inspection = await inspect(root, {
      listTrackedKeyPaths: async () => [
        KEY_FILE,
        `config/${KEY_FILE}`,
        `weird\u001b[31mdir/${KEY_FILE}`,
      ],
    });

    expect(inspection.status).toBe("error");
    expect(
      inspection.findings.map((finding) => [finding.code, finding.subject])
    ).toEqual([
      ["env-key-tracked", KEY_FILE],
      ["env-key-tracked", `config/${KEY_FILE}`],
      ["env-key-tracked", `<unprintable-path>/${KEY_FILE}`],
    ]);
    expect(inspection.findings[0]?.remedy).toContain(
      `git rm --cached -- ${KEY_FILE}`
    );
    expect(serialized(inspection)).not.toContain("\u001b");
  });

  test("a checkout-local key git does not ignore is a warning with a value-free remedy", async () => {
    const root = await tempProject();
    const key = generatedKey();
    await writeKey({ path: join(root, KEY_FILE), text: key, mode: 0o600 });

    const inspection = await inspect(root, {
      isLocalKeyIgnored: async () => false,
    });

    expect(inspection.status).toBe("warn");
    expect(inspection.findings).toEqual([
      {
        code: "env-key-unignored",
        status: "warn",
        subject: KEY_FILE,
        remedy: `printf '\\n%s\\n' ${KEY_FILE} >> .gitignore, then confirm 'git status' no longer lists ${KEY_FILE}.`,
      },
    ]);
    expect(serialized(inspection)).toContain(
      "env-key-unignored: .hack.secret.key is not ignored by git"
    );
    expectValueFree({ output: serialized(inspection), root, secrets: [key] });
  });

  test("negative control: an ignored, unknown or absent local key is not reported as unignored", async () => {
    const root = await tempProject();
    // Absent local key: the probe is not consulted at all.
    expect(
      codes(await inspect(root, { isLocalKeyIgnored: async () => false }))
    ).toEqual(["env-key-absent"]);

    await writeKey({
      path: join(root, KEY_FILE),
      text: generatedKey(),
      mode: 0o600,
    });
    for (const probe of [
      async () => true,
      async () => null,
      () => Promise.reject(new Error("git exploded")),
    ]) {
      expect(codes(await inspect(root, { isLocalKeyIgnored: probe }))).toEqual([
        "env-key-ok",
      ]);
    }
  });

  test("only the checkout-local key is checked for ignore rules", async () => {
    const root = await tempProject();
    const sharedPath = join(root, "git-common", KEY_FILE);
    await mkdir(join(root, "git-common"));
    await writeKey({ path: sharedPath, text: generatedKey(), mode: 0o600 });

    const inspection = await inspect(root, {
      candidates: [localCandidate(root), { role: "shared", path: sharedPath }],
      isLocalKeyIgnored: async () => false,
    });

    expect(codes(inspection)).toEqual(["env-key-ok"]);
  });

  test("an unavailable git listing is not reported as tracked", async () => {
    const root = await tempProject();
    await writeKey({
      path: join(root, KEY_FILE),
      text: generatedKey(),
      mode: 0o600,
    });

    const inspection = await inspect(root, {
      listTrackedKeyPaths: () => Promise.reject(new Error("git exploded")),
    });
    expect(codes(inspection)).toEqual(["env-key-ok"]);
  });

  test("a key copy in a public artifact directory is an error", async () => {
    const root = await tempProject();
    const key = generatedKey();
    await writeKey({ path: join(root, KEY_FILE), text: key, mode: 0o600 });
    await mkdir(join(root, "public"));
    await writeKey({
      path: join(root, "public", KEY_FILE),
      text: key,
      mode: 0o600,
    });

    const inspection = await inspect(root);

    expect(inspection.status).toBe("error");
    expect(inspection.findings).toEqual([
      {
        code: "env-key-public-path",
        status: "error",
        subject: `public/${KEY_FILE}`,
        remedy: `rm -- public/${KEY_FILE}, then rotate the key: a published copy is not secret.`,
      },
    ]);
  });

  test("nested monorepo public artifact copies are errors with project-relative subjects", async () => {
    const root = await tempProject();
    const key = generatedKey();
    await writeKey({ path: join(root, KEY_FILE), text: key, mode: 0o600 });
    for (const dir of [
      ["apps", "web", "public"],
      ["packages", "site", "dist"],
      ["apps", "docs", ".next"],
    ]) {
      await mkdir(join(root, ...dir), { recursive: true });
      await writeKey({
        path: join(root, ...dir, KEY_FILE),
        text: key,
        mode: 0o600,
      });
    }

    const inspection = await inspect(root);

    expect(inspection.status).toBe("error");
    expect(
      inspection.findings.map((finding) => [finding.code, finding.subject])
    ).toEqual([
      ["env-key-public-path", `apps/docs/.next/${KEY_FILE}`],
      ["env-key-public-path", `apps/web/public/${KEY_FILE}`],
      ["env-key-public-path", `packages/site/dist/${KEY_FILE}`],
    ]);
    expect(inspection.findings[1]?.remedy).toBe(
      `rm -- apps/web/public/${KEY_FILE}, then rotate the key: a published copy is not secret.`
    );
    expectValueFree({ output: serialized(inspection), root, secrets: [key] });
  });

  test("negative control: the nested walk skips node_modules, .git and symlinked directories", async () => {
    const root = await tempProject();
    const key = generatedKey();
    await writeKey({ path: join(root, KEY_FILE), text: key, mode: 0o600 });
    for (const dir of [
      ["node_modules", "pkg", "dist"],
      [".git", "public"],
      ["apps", "web", "node_modules", "lib", "public"],
      ["outside", "public"],
    ]) {
      await mkdir(join(root, ...dir), { recursive: true });
      await writeKey({
        path: join(root, ...dir, KEY_FILE),
        text: key,
        mode: 0o600,
      });
    }
    await mkdir(join(root, "apps", "linked"), { recursive: true });
    await symlink(
      join(root, "outside", "public"),
      join(root, "apps", "linked", "public")
    );
    // A key directly in a non-artifact directory is not a public copy.
    await writeKey({
      path: join(root, "apps", "web", KEY_FILE),
      text: key,
      mode: 0o600,
    });

    const inspection = await inspect(root);

    expect(
      inspection.findings.map((finding) => [finding.code, finding.subject])
    ).toEqual([["env-key-public-path", `outside/public/${KEY_FILE}`]]);
  });

  test("the nested walk is depth bounded", async () => {
    const root = await tempProject();
    const key = generatedKey();
    await writeKey({ path: join(root, KEY_FILE), text: key, mode: 0o600 });
    const deepest = ["a", "b", "c", "d", "e", "public"];
    const tooDeep = ["a", "b", "c", "d", "e", "f", "public"];
    for (const dir of [deepest, tooDeep]) {
      await mkdir(join(root, ...dir), { recursive: true });
      await writeKey({
        path: join(root, ...dir, KEY_FILE),
        text: key,
        mode: 0o600,
      });
    }

    const inspection = await inspect(root);

    expect(inspection.findings.map((finding) => finding.subject)).toEqual([
      `a/b/c/d/e/public/${KEY_FILE}`,
    ]);
  });

  test("the nested walk stops after its directory bound", async () => {
    const root = await tempProject();
    for (const pkg of ["a", "b", "c"]) {
      await mkdir(join(root, pkg, "public"), { recursive: true });
    }

    // Breadth-first in name order: the root, then a, b and c.
    expect(await findNestedPublicArtifactDirs({ projectRoot: root })).toEqual([
      "a/public",
      "b/public",
      "c/public",
    ]);
    expect(
      await findNestedPublicArtifactDirs({
        projectRoot: root,
        limits: { maxDirectories: 3 },
      })
    ).toEqual(["a/public", "b/public"]);
  });

  test("the nested walk stops after its entry bound, counting every entry read", async () => {
    const root = await tempProject();
    for (const pkg of ["a", "b"]) {
      await mkdir(join(root, pkg, "public"), { recursive: true });
    }
    for (const file of ["f1", "f2", "f3"]) {
      await writeFile(join(root, file), "x");
    }

    // The root holds five entries; reading a adds one more.
    expect(
      await findNestedPublicArtifactDirs({
        projectRoot: root,
        limits: { maxEntries: 6 },
      })
    ).toEqual(["a/public"]);
    expect(
      await findNestedPublicArtifactDirs({
        projectRoot: root,
        limits: { maxEntries: 7 },
      })
    ).toEqual(["a/public", "b/public"]);
  });

  test("the default directory bound is the documented 4096", async () => {
    expect(ENV_KEY_PUBLIC_WALK_MAX_DIRECTORIES).toBe(4096);
    const root = await tempProject();
    const key = generatedKey();
    await writeKey({ path: join(root, KEY_FILE), text: key, mode: 0o600 });
    // The root is directory 1; "zz" sorts after the fillers.
    const fillers = ENV_KEY_PUBLIC_WALK_MAX_DIRECTORIES - 2;
    for (let index = 0; index < fillers; index++) {
      await mkdir(join(root, `a${String(index).padStart(4, "0")}`));
    }
    await mkdir(join(root, "zz", "public"), { recursive: true });
    await writeKey({
      path: join(root, "zz", "public", KEY_FILE),
      text: key,
      mode: 0o600,
    });

    expect(
      (await inspect(root)).findings.map((finding) => finding.subject)
    ).toEqual([`zz/public/${KEY_FILE}`]);

    // One more filler pushes "zz" past the bound: it is never read.
    await mkdir(join(root, "a9999"));
    expect(codes(await inspect(root))).toEqual(["env-key-ok"]);
  }, 30_000);

  test("an unprintable nested path is reported without echoing it", async () => {
    const root = await tempProject();
    const key = generatedKey();
    await writeKey({ path: join(root, KEY_FILE), text: key, mode: 0o600 });
    const odd = "we ird$(x)";
    await mkdir(join(root, odd, "public"), { recursive: true });
    await writeKey({
      path: join(root, odd, "public", KEY_FILE),
      text: key,
      mode: 0o600,
    });

    const inspection = await inspect(root);

    expect(inspection.findings).toEqual([
      {
        code: "env-key-public-path",
        status: "error",
        subject: `<unprintable-path>/${KEY_FILE}`,
        remedy:
          "Remove the key copy from the public artifact directory, then rotate the key: a published copy is not secret.",
      },
    ]);
    expect(serialized(inspection)).not.toContain(odd);
  });

  test("findings are ordered most severe first", async () => {
    const root = await tempProject();
    await writeKey({ path: join(root, KEY_FILE), text: "short", mode: 0o644 });

    const inspection = await inspect(root, {
      listTrackedKeyPaths: async () => [KEY_FILE],
    });

    expect(codes(inspection)).toEqual([
      "env-key-tracked",
      "env-key-weak-permissions",
      "env-key-wrong-length",
    ]);
  });

  test("no key anywhere reports env-key-absent", async () => {
    const root = await tempProject();

    const inspection = await inspect(root);
    expect(inspection.status).toBe("ok");
    expect(codes(inspection)).toEqual(["env-key-absent"]);
  });

  test("the HACK_ENV_SECRET_KEY fallback is classified without echoing it", async () => {
    const root = await tempProject();
    const weak = "not-a-real-key";

    const weakInspection = await inspect(root, {
      env: { HACK_ENV_SECRET_KEY: weak },
    });
    expect(weakInspection.findings.map((f) => [f.code, f.subject])).toEqual([
      ["env-key-wrong-length", "$HACK_ENV_SECRET_KEY"],
    ]);
    expectValueFree({
      output: serialized(weakInspection),
      root,
      secrets: [weak],
    });

    const strong = await inspect(root, {
      env: { HACK_ENV_SECRET_KEY: generatedKey() },
    });
    expect(codes(strong)).toEqual(["env-key-ok"]);
  });

  test("a key file takes precedence over the environment fallback", async () => {
    const root = await tempProject();
    await writeKey({
      path: join(root, KEY_FILE),
      text: generatedKey(),
      mode: 0o600,
    });

    const inspection = await inspect(root, {
      env: { HACK_ENV_SECRET_KEY: "weak" },
    });
    expect(codes(inspection)).toEqual(["env-key-ok"]);
  });

  test("shared and primary keys use fixed labels and safe remedies", async () => {
    const root = await tempProject();
    const sharedDir = join(root, "common");
    const primaryDir = join(root, "primary");
    await mkdir(sharedDir);
    await mkdir(primaryDir);
    await writeKey({
      path: join(sharedDir, KEY_FILE),
      text: generatedKey(),
      mode: 0o640,
    });
    await writeKey({
      path: join(primaryDir, KEY_FILE),
      text: generatedKey(),
      mode: 0o604,
    });

    const inspection = await inspect(root, {
      candidates: [
        localCandidate(root),
        { role: "shared", path: join(sharedDir, KEY_FILE) },
        { role: "primary", path: join(primaryDir, KEY_FILE) },
      ],
    });

    expect(inspection.findings).toEqual([
      {
        code: "env-key-weak-permissions",
        status: "warn",
        subject: `<git-common-dir>/${KEY_FILE}`,
        remedy: `chmod 600 "$(git rev-parse --git-common-dir)/${KEY_FILE}"`,
      },
      {
        code: "env-key-weak-permissions",
        status: "warn",
        subject: `<primary-checkout>/${KEY_FILE}`,
        remedy:
          "Run 'hack doctor' in the primary checkout and follow its env key guidance.",
      },
    ]);
    expectValueFree({ output: serialized(inspection), root, secrets: [] });
  });

  test("permission and ownership checks are skipped without a POSIX uid", async () => {
    const root = await tempProject();
    await writeKey({
      path: join(root, KEY_FILE),
      text: generatedKey(),
      mode: 0o644,
    });

    expect(codes(await inspect(root, { uid: null }))).toEqual(["env-key-ok"]);
  });

  test("doctor JSON carries the closed envKey payload", async () => {
    const root = await tempProject();
    await writeKey({
      path: join(root, KEY_FILE),
      text: generatedKey(),
      mode: 0o644,
    });
    const check = envKeyCheckResult(await inspect(root));

    const data = buildDoctorJsonData({
      results: [{ ...check, durationMs: 3 }],
    });

    expect(data.checks[0]?.id).toBe("env key");
    expect(data.checks[0]?.status).toBe("warn");
    expect(data.checks[0]?.detail).toContain("env-key-weak-permissions");
    expect(data.checks[0]?.envKey?.findings.map((f) => f.code)).toEqual([
      "env-key-weak-permissions",
    ]);
  });
});

describe("classifyEnvKeyText", () => {
  test("accepts generated keys and other 256-bit encodings", () => {
    for (let index = 0; index < 200; index += 1) {
      expect(classifyEnvKeyText(generatedKey())).toBeNull();
      expect(classifyEnvKeyText(randomBytes(32).toString("base64"))).toBeNull();
      expect(classifyEnvKeyText(randomBytes(32).toString("hex"))).toBeNull();
    }
  });

  test("rejects short and repetitive text", () => {
    expect(classifyEnvKeyText("")).toBe("env-key-wrong-length");
    expect(classifyEnvKeyText(generatedKey().slice(0, 42))).toBe(
      "env-key-wrong-length"
    );
    expect(classifyEnvKeyText("a".repeat(64))).toBe("env-key-low-entropy");
    expect(classifyEnvKeyText("abcdefg".repeat(10))).toBe(
      "env-key-low-entropy"
    );
  });
});

describe("gitListTrackedKeyPaths", () => {
  test("lists tracked key copies at any depth in a temp repository", async () => {
    const root = await tempProject();
    const gitEnv = {
      PATH: process.env.PATH ?? "",
      HOME: root,
      GIT_CONFIG_NOSYSTEM: "1",
      GIT_CONFIG_GLOBAL: "/dev/null",
    };
    const git = async (args: readonly string[]) => {
      const proc = Bun.spawn(["git", "-C", root, ...args], {
        env: fixtureGitEnv({ env: gitEnv }),
        stdin: "ignore",
        stdout: "ignore",
        stderr: "ignore",
      });
      expect(await proc.exited).toBe(0);
    };
    await git(["init", "-q"]);
    await mkdir(join(root, "nested", "deeper"), { recursive: true });
    await writeFile(join(root, KEY_FILE), "x");
    await writeFile(join(root, "nested", "deeper", KEY_FILE), "x");
    await writeFile(join(root, "nested", `not${KEY_FILE}`), "x");
    await git(["add", "-f", "--", "."]);

    expect(await gitListTrackedKeyPaths({ projectRoot: root })).toEqual([
      KEY_FILE,
      `nested/deeper/${KEY_FILE}`,
    ]);
  });

  test("returns null outside a git work tree", async () => {
    const root = await tempProject();
    expect(await gitListTrackedKeyPaths({ projectRoot: root })).toBeNull();
  });
});

/**
 * Runs `run` with git's global and system configuration (and so any personal
 * excludes file) out of reach, restoring the previous environment.
 */
async function withPrivateGitEnvironment<T>(
  home: string,
  run: () => Promise<T>
): Promise<T> {
  const overrides: Record<string, string> = {
    HOME: home,
    XDG_CONFIG_HOME: join(home, ".config"),
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_CONFIG_GLOBAL: "/dev/null",
  };
  const previous = Object.fromEntries(
    Object.keys(overrides).map((key) => [key, process.env[key]])
  );
  Object.assign(process.env, overrides);
  try {
    return await run();
  } finally {
    for (const [key, value] of Object.entries(previous)) {
      if (value === undefined) {
        Reflect.deleteProperty(process.env, key);
      } else {
        process.env[key] = value;
      }
    }
  }
}

describe("gitIsLocalKeyIgnored", () => {
  test("follows the work tree's ignore rules and is null outside git", async () => {
    const root = await tempProject();
    const repo = join(root, "repo");
    const outside = join(root, "outside");
    await mkdir(repo);
    await mkdir(outside);
    await withPrivateGitEnvironment(join(root, "home"), async () => {
      expect(await gitIsLocalKeyIgnored({ projectRoot: outside })).toBeNull();
      const init = Bun.spawn(["git", "-C", repo, "init", "-q"], {
        env: fixtureGitEnv(),
        stdin: "ignore",
        stdout: "ignore",
        stderr: "ignore",
      });
      expect(await init.exited).toBe(0);
      await writeFile(join(repo, KEY_FILE), "x");
      expect(await gitIsLocalKeyIgnored({ projectRoot: repo })).toBe(false);
      await writeFile(join(repo, ".gitignore"), `${KEY_FILE}\n`);
      expect(await gitIsLocalKeyIgnored({ projectRoot: repo })).toBe(true);
    });
  });
});

describe("printed key recovery commands leave nothing git can collect (HACK-2165)", () => {
  const KEY = "synthetic-recovery-key-material\n";

  async function sandbox() {
    const root = await mkdtemp(join(tmpdir(), "hack-key-recovery-"));
    dirsForRecovery.push(root);
    const home = join(root, "home");
    const project = join(root, "project");
    await mkdir(home);
    await mkdir(project);
    await git(project, ["init", "-q", "-b", "main"]);
    await writeFile(join(project, ".gitignore"), ".hack.secret.key\n");
    return { root, home, project };
  }

  async function git(cwd: string, args: readonly string[]): Promise<string> {
    const proc = Bun.spawn(["git", ...args], {
      cwd,
      env: fixtureGitEnv(),
      stdout: "pipe",
      stderr: "ignore",
    });
    const out = await new Response(proc.stdout).text();
    expect(await proc.exited).toBe(0);
    return out;
  }

  async function run(cwd: string, home: string, command: string) {
    const proc = Bun.spawn(["sh", "-c", command], {
      cwd,
      env: fixtureGitEnv({ env: { HOME: home } }),
      stdout: "ignore",
      stderr: "ignore",
    });
    return await proc.exited;
  }

  const untracked = async (dir: string) =>
    (await git(dir, ["status", "--porcelain", "--untracked-files=all"]))
      .split("\n")
      .filter(Boolean);

  test("rotation copies the key outside the checkout, then removes it", async () => {
    const box = await sandbox();
    await writeFile(join(box.project, KEY_FILE), KEY, { mode: 0o600 });
    expect(
      await run(box.project, box.home, retiredKeyCopyCommand(KEY_FILE))
    ).toBe(0);
    expect(
      await lstat(join(box.project, KEY_FILE)).catch(() => null)
    ).toBeNull();
    const retired = await readdir(join(box.home, ".hack", "retired-keys"));
    expect(retired).toHaveLength(1);
    expect(
      await readFile(
        join(box.home, ".hack", "retired-keys", retired[0] ?? ""),
        "utf8"
      )
    ).toBe(KEY);
    expect(await untracked(box.project)).toEqual(["?? .gitignore"]);
  });

  test("rotation stops without copying when the retired-key directory is in a git checkout", async () => {
    const box = await sandbox();
    await git(box.home, ["init", "-q", "-b", "main"]);
    await writeFile(join(box.project, KEY_FILE), KEY, { mode: 0o600 });
    expect(
      await run(box.project, box.home, retiredKeyCopyCommand(KEY_FILE))
    ).not.toBe(0);
    expect(await readFile(join(box.project, KEY_FILE), "utf8")).toBe(KEY);
    expect(await readdir(join(box.home, ".hack", "retired-keys"))).toEqual([]);
    expect(await untracked(box.home)).toEqual([]);
  });

  test("rotation stops for a .git file (a linked worktree or submodule) above the directory", async () => {
    const box = await sandbox();
    await writeFile(join(box.home, ".git"), "gitdir: /elsewhere/.git\n");
    await writeFile(join(box.project, KEY_FILE), KEY, { mode: 0o600 });
    expect(
      await run(box.project, box.home, retiredKeyCopyCommand(KEY_FILE))
    ).not.toBe(0);
    expect(await readFile(join(box.project, KEY_FILE), "utf8")).toBe(KEY);
    expect(await readdir(join(box.home, ".hack", "retired-keys"))).toEqual([]);
  });

  test("rotation checks the resolved directory: a ~/.hack linked into a checkout stops it", async () => {
    const box = await sandbox();
    const checkout = join(box.root, "dotfiles");
    await mkdir(checkout);
    await git(checkout, ["init", "-q", "-b", "main"]);
    await mkdir(join(checkout, "hack"));
    await symlink(join(checkout, "hack"), join(box.home, ".hack"));
    await writeFile(join(box.project, KEY_FILE), KEY, { mode: 0o600 });
    expect(
      await run(box.project, box.home, retiredKeyCopyCommand(KEY_FILE))
    ).not.toBe(0);
    expect(await readFile(join(box.project, KEY_FILE), "utf8")).toBe(KEY);
    expect(await readdir(join(checkout, "hack", "retired-keys"))).toEqual([]);
    expect(await untracked(checkout)).toEqual([]);
  });

  for (const [label, override] of [
    [
      "a stale GIT_DIR",
      (root: string) => ({ GIT_DIR: join(root, "gone.git") }),
    ],
    [
      "a discovery ceiling",
      (root: string) => ({ GIT_CEILING_DIRECTORIES: join(root, "home") }),
    ],
    [
      "a stale GIT_OBJECT_DIRECTORY",
      (root: string) => ({ GIT_OBJECT_DIRECTORY: join(root, "gone-objects") }),
    ],
    [
      "a stale GIT_DIR and GIT_OBJECT_DIRECTORY together",
      (root: string) => ({
        GIT_DIR: join(root, "gone.git"),
        GIT_OBJECT_DIRECTORY: join(root, "gone-objects"),
      }),
    ],
    ["a stray GIT_WORK_TREE", (root: string) => ({ GIT_WORK_TREE: root })],
  ] as const) {
    test(`rotation finds a home checkout despite ${label} in the shell`, async () => {
      const box = await sandbox();
      await git(box.home, ["init", "-q", "-b", "main"]);
      await writeFile(join(box.project, KEY_FILE), KEY, { mode: 0o600 });
      const proc = Bun.spawn(["sh", "-c", retiredKeyCopyCommand(KEY_FILE)], {
        cwd: box.project,
        env: {
          ...fixtureGitEnv({ env: { HOME: box.home } }),
          ...override(box.root),
        },
        stdout: "ignore",
        stderr: "ignore",
      });
      expect(await proc.exited).not.toBe(0);
      expect(await readFile(join(box.project, KEY_FILE), "utf8")).toBe(KEY);
      expect(await readdir(join(box.home, ".hack", "retired-keys"))).toEqual(
        []
      );
      expect(await untracked(box.home)).toEqual([]);
    });
  }

  // The command is printed for a person to paste into their own shell; zsh
  // (the macOS default) does not word-split a parameter the way sh does.
  for (const shell of [["sh"], ["bash"], ["zsh", "-f"]] as const) {
    const name = shell.join(" ");
    const runIn = async (
      box: { project: string; home: string; root: string },
      extra: Record<string, string>
    ) => {
      const proc = Bun.spawn(
        [...shell, "-c", retiredKeyCopyCommand(KEY_FILE)],
        {
          cwd: box.project,
          env: { ...fixtureGitEnv({ env: { HOME: box.home } }), ...extra },
          stdout: "ignore",
          stderr: "ignore",
        }
      );
      return await proc.exited;
    };
    test.skipIf(Bun.which(shell[0]) === null)(
      `rotation under ${name} retires the key when the directory is outside every checkout`,
      async () => {
        const box = await sandbox();
        await writeFile(join(box.project, KEY_FILE), KEY, { mode: 0o600 });
        expect(await runIn(box, {})).toBe(0);
        expect(
          await lstat(join(box.project, KEY_FILE)).catch(() => null)
        ).toBeNull();
        expect(
          await readdir(join(box.home, ".hack", "retired-keys"))
        ).toHaveLength(1);
      }
    );
    test.skipIf(Bun.which(shell[0]) === null || process.getuid?.() === 0)(
      `rotation under ${name} stops for a home checkout whose .git cannot be read`,
      async () => {
        const box = await sandbox();
        await git(box.home, ["init", "-q", "-b", "main"]);
        await writeFile(join(box.project, KEY_FILE), KEY, { mode: 0o600 });
        await chmod(join(box.home, ".git"), 0o000);
        try {
          expect(await runIn(box, {})).not.toBe(0);
        } finally {
          await chmod(join(box.home, ".git"), 0o755);
        }
        expect(await readFile(join(box.project, KEY_FILE), "utf8")).toBe(KEY);
        expect(await readdir(join(box.home, ".hack", "retired-keys"))).toEqual(
          []
        );
      }
    );
    test.skipIf(Bun.which(shell[0]) === null)(
      `rotation under ${name} stops for a home checkout despite a stale GIT_DIR and GIT_OBJECT_DIRECTORY`,
      async () => {
        const box = await sandbox();
        await git(box.home, ["init", "-q", "-b", "main"]);
        await writeFile(join(box.project, KEY_FILE), KEY, { mode: 0o600 });
        expect(
          await runIn(box, {
            GIT_DIR: join(box.root, "gone.git"),
            GIT_OBJECT_DIRECTORY: join(box.root, "gone-objects"),
          })
        ).not.toBe(0);
        expect(await readFile(join(box.project, KEY_FILE), "utf8")).toBe(KEY);
        expect(await readdir(join(box.home, ".hack", "retired-keys"))).toEqual(
          []
        );
      }
    );
  }

  test("the symlink repair leaves a private regular key and no intermediate copy", async () => {
    const box = await sandbox();
    const target = join(box.root, "elsewhere.key");
    await writeFile(target, KEY, { mode: 0o600 });
    await symlink(target, join(box.project, KEY_FILE));
    expect(
      await run(box.project, box.home, symlinkKeyRepairCommand(KEY_FILE))
    ).toBe(0);
    const key = await lstat(join(box.project, KEY_FILE));
    expect(key.isFile()).toBe(true);
    expect(key.mode & 0o777).toBe(0o600);
    expect(await readFile(join(box.project, KEY_FILE), "utf8")).toBe(KEY);
    expect((await readdir(box.project)).sort()).toEqual(
      [".git", ".gitignore", KEY_FILE].sort()
    );
    expect(await untracked(box.project)).toEqual(["?? .gitignore"]);
  });
});

const dirsForRecovery: string[] = [];
afterEach(async () => {
  for (const dir of dirsForRecovery.splice(0)) {
    await rm(dir, { recursive: true, force: true });
  }
});
