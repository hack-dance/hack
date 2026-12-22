import { afterEach, expect, spyOn, test } from "bun:test";
import * as fs from "node:fs/promises";
import {
  appendFile,
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  readlink,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { YAML } from "bun";

import { LEGACY_ENV_SERVICE_SCOPE_MESSAGE } from "../src/cli/env-arguments.ts";
import {
  PROJECT_COMPOSE_FILENAME,
  PROJECT_CONFIG_FILENAME,
} from "../src/constants.ts";
import { ClosedCliError, HackCliError } from "../src/lib/cli-result.ts";
import {
  canMigrateCheckoutLegacyDotenv,
  collectLegacyProjectEnvCleanupCandidates,
  ENV_SCOPE_INVALID_MESSAGE,
  findUnmigratedLegacyDotenv,
  inspectProjectEnvMaterialization,
  LegacyDotenvMigrationRefusalError,
  type LegacyProjectEnvMigration,
  materializeProjectEnv,
  migrateLegacyProjectEnv,
  ProjectEnvLayerPathConflictError,
  projectEnvConfigExistsForMutation,
  replaceLocalLayerPrivately,
  resolveProjectEnvConfig,
  selectProjectEnvValues,
  setProjectEnvValue,
} from "../src/lib/project-env-config.ts";
import { resolveEnvMeta } from "../src/lib/project-meta.ts";
import { fixtureGitEnv } from "./helpers/fixture-git.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { sourceCliTranspilerCache } from "./helpers/source-cli-transpiler-cache.ts";

/**
 * HACK-1370: `hack env set`/`unset` in a legacy `.hack/.env` project refuse a
 * `--service` scope instead of silently changing the global value; a layer
 * entry that is not a usable file refuses (E_PATH_CONFLICT) instead of
 * selecting the legacy file; reads of an invalid layer print one closed
 * line, never a stack; and the doctor migration the refusal names keeps the
 * gitignored values out of tracked layers and refuses, writing nothing, what
 * it cannot migrate safely.
 *
 * Isolation: every child gets a private HOME, global config and Docker client
 * config inside a temp directory, and an `encrypted_file` secret backend in
 * that directory with an env-provided key and the keychain fallback disabled,
 * so no keychain, Docker socket or user file is reached even if a guard under
 * test is removed. Every value is a synthetic test string.
 */

const REPO_ROOT = resolve(import.meta.dir, "..");
const transpilerCache = sourceCliTranspilerCache();
const ENTRYPOINT = resolve(REPO_ROOT, "index.ts");
const NEW_VALUE = ["synthetic", "legacy", "scope", "7e41"].join("-");
const KEPT_VALUE = ["synthetic", "kept", "c0d2"].join("-");
const BAD_SCOPE_ARGUMENT = "Bad Scope synthetic-91fa!";
const LAYER = `version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    KEPT_SETTING: ${KEPT_VALUE}\n`;

const tempDirs = new Set<string>();

test("a refusal after updating gitignore does not claim nothing was written", async () => {
  const repo = await createLegacyRepo();
  await writeFile(resolve(repo.projectDir, ".env"), "EXTRA=synthetic\n");
  await git({ repo, args: ["init", "-q"] });
  const path = resolve(repo.projectDir, ".gitignore");
  await writeFile(
    path,
    "# managed by hack — machine-local generated files (do not edit between markers)\n# end managed by hack\n!hack.env.local.yaml\n"
  );
  const before = await readFile(path, "utf8");
  const error = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  expect(await readFile(path, "utf8")).not.toBe(before);
  expect((error as Error).message).not.toContain("Nothing was written");
  expect((error as Error).message).toContain("legacy files are kept");
});

test("doctor refuses with a repair for a linked layer and undelivered legacy values", async () => {
  const repo = await createLegacyRepo();
  await writeFile(resolve(repo.projectDir, ".env"), "EXTRA=synthetic\n");
  const target = resolve(repo.projectDir, "layer-copy.yaml");
  await writeFile(target, LAYER_EMPTY);
  await symlink(target, resolve(repo.projectDir, "hack.env.default.yaml"));
  await expect(
    canMigrateCheckoutLegacyDotenv({
      projectRoot: repo.projectRoot,
      projectDir: repo.projectDir,
      serviceNames: ["api"],
    })
  ).rejects.toThrow("Replace symlinked env layers with regular files");
  expect(await readFile(target, "utf8")).toBe(LAYER_EMPTY);
  const doctor = await runCli({
    repo,
    args: ["doctor", "--migrate-env-config", "--path", repo.projectRoot],
  });
  expect(doctor.stdout + doctor.stderr).toContain(
    "Replace symlinked env layers with regular files"
  );
  expect(doctor.stdout + doctor.stderr).not.toContain(
    "Project already uses the new env config files."
  );
  await rm(resolve(repo.projectDir, "hack.env.default.yaml"));
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { EXTRA: "synthetic" },
  });
}, 60_000);

for (const source of ["environment", "env_file"]) {
  test(`overlay-only Compose ${source} conflict names the legacy overlay in its remedy`, async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, ".env.staging"),
      "EXTRA=synthetic\n"
    );
    await writeFile(resolve(repo.projectDir, "other.env"), "EXTRA=other\n");
    await writeFile(
      resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
      source === "environment"
        ? "services:\n  api:\n    image: alpine:3.20\n    environment:\n      EXTRA: other\n"
        : "services:\n  api:\n    image: alpine:3.20\n    env_file: [other.env]\n"
    );
    const error = await migrateLegacyRepo(repo, {
      migrateUndeclaredDotenv: true,
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
    expect((error as Error).message).toContain(
      "legacy .env file or overlay that sets it"
    );
    expect((error as Error).message).not.toContain("from the .hack/.env file");
  });
}

test("accepted: a checkout local overlay can conservatively block base migration", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  for (const name of ["hack.env.staging.yaml", "hack.env.staging.local.yaml"]) {
    await writeFile(
      resolve(repo.projectDir, name),
      LAYER_EMPTY.replace(
        "environment: default",
        "environment: staging"
      ).replace("global: {}", "global:\n    EXTRA: overlay")
    );
  }
  await writeFile(resolve(repo.projectDir, ".env"), "EXTRA=base\n");
  const before = await readFile(
    resolve(repo.projectDir, "hack.env.staging.local.yaml"),
    "utf8"
  );
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '"EXTRA" for "staging"',
    hidden: ["EXTRA=base"],
  });
  expect(
    await readFile(
      resolve(repo.projectDir, "hack.env.staging.local.yaml"),
      "utf8"
    )
  ).toBe(before);
});

test("a later merge refusal reports that the first merge can remain", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(resolve(repo.projectDir, ".env"), "EXTRA=base\n");
  await writeFile(resolve(repo.projectDir, ".env.staging"), "EXTRA=stage\n");
  const base = resolve(repo.projectDir, "hack.env.local.yaml");
  const overlay = resolve(repo.projectDir, "hack.env.staging.local.yaml");
  await writeFile(base, LAYER_EMPTY);
  await writeFile(
    overlay,
    LAYER_EMPTY.replace("environment: default", "environment: staging")
  );
  const original = fs.rename;
  const spy = spyOn(fs, "rename").mockImplementation(async (from, to) => {
    await original(from, to);
    if (String(to) === base) {
      await appendFile(overlay, "# concurrent edit\n");
    }
  });
  let error: unknown;
  try {
    error = await migrateLegacyRepo(repo, {
      migrateUndeclaredDotenv: true,
    }).catch((caught: unknown) => caught);
  } finally {
    spy.mockRestore();
  }
  expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  expect((error as Error).message).toContain(
    "Earlier migration writes may remain"
  );
  expect((error as Error).message).not.toContain("Nothing was written");
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { EXTRA: "base" },
  });
  expect(await readFile(resolve(repo.projectDir, ".env"), "utf8")).toBe(
    "EXTRA=base\n"
  );
});

test("measured contract .env.default refuses before publishing a base or recovery command", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.json"),
    '{"version":1,"vars":[]}\n'
  );
  await writeFile(
    resolve(repo.projectDir, ".env.default"),
    "EXTRA=synthetic\n"
  );
  const before = await readdir(repo.projectDir);
  const result = await runCli({
    repo,
    args: ["env", "exec", "--path", repo.projectRoot, "--", "true"],
  });
  const output = result.stdout + result.stderr;
  expect(result.exitCode).not.toBe(0);
  expect(output).toContain(".env.default would overwrite the base");
  expect(output).not.toContain("--env default");
  expect(await readdir(repo.projectDir)).toEqual(before);
});

afterEach(async () => {
  for (const tempDir of tempDirs) {
    await rm(tempDir, { recursive: true, force: true });
  }
  tempDirs.clear();
});

type Repo = {
  readonly root: string;
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly storePath: string;
};

/** Every service lists the base file, which is how a project accepts global delivery. */
const LISTED_COMPOSE =
  "services:\n  api:\n    image: alpine:3.20\n    env_file:\n      - path: .env\n        required: false\n";

/** Selects staging on every launch and lists it, so its values can migrate. */
async function useStagingAsDefaultOverlay(repo: Repo): Promise<void> {
  const configPath = resolve(repo.projectDir, PROJECT_CONFIG_FILENAME);
  const config = JSON.parse(await readFile(configPath, "utf8")) as Record<
    string,
    unknown
  >;
  await writeFile(
    configPath,
    `${JSON.stringify({ ...config, env: { defaultOverlay: "staging" } })}\n`
  );
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  api:\n    image: alpine:3.20\n    env_file:\n      - path: .env\n        required: false\n      - path: .env.staging\n        required: false\n"
  );
}

async function createLegacyRepo(): Promise<Repo> {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "hack-env-legacy-scope-"))
  );
  tempDirs.add(root);
  const projectRoot = resolve(root, "repo");
  const projectDir = resolve(projectRoot, ".hack");
  const storePath = resolve(root, "secrets.enc.json");
  await mkdir(projectDir, { recursive: true });
  await writeFile(
    resolve(projectDir, PROJECT_COMPOSE_FILENAME),
    LISTED_COMPOSE
  );
  await writeFile(
    resolve(projectDir, PROJECT_CONFIG_FILENAME),
    `${JSON.stringify(
      {
        name: "env-legacy-scope",
        dev_host: "env-legacy-scope.hack",
        controlPlane: {
          secrets: {
            backend: "encrypted_file",
            encryptedFile: { path: storePath },
          },
        },
      },
      null,
      2
    )}\n`
  );
  return { root, projectRoot, projectDir, storePath };
}

type CliRun = {
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
};

async function runCli(opts: {
  readonly repo: Repo;
  readonly args: readonly string[];
  readonly stdin?: string;
  readonly logger?: string;
}): Promise<CliRun> {
  const proc = Bun.spawn([process.execPath, ENTRYPOINT, ...opts.args], {
    cwd: opts.repo.projectRoot,
    env: privateCliEnv({
      root: opts.repo.root,
      env: {
        BUN_RUNTIME_TRANSPILER_CACHE_PATH: transpilerCache(),
        HACK_GLOBAL_CONFIG_PATH: join(opts.repo.root, "hack-config.json"),
        HACK_HOME: join(opts.repo.root, "hack-home"),
        HACK_LOGGER: opts.logger ?? "console",
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
        HACK_NO_INTERACTIVE: "1",
        HACK_SECRETS_FILE_KEY: ["legacy", "scope", "test", "key"].join("-"),
        HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK: "1",
        GIT_CONFIG_NOSYSTEM: "1",
        GIT_CONFIG_GLOBAL: "/dev/null",
      },
    }),
    stdin: "pipe",
    stdout: "pipe",
    stderr: "pipe",
  });
  proc.stdin.write(opts.stdin ?? "");
  await proc.stdin.end();
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

/** Output lines that carry text, ignoring the clack frame (`│`, `■`, ...). */
function textLines(run: CliRun): string[] {
  return `${run.stdout}\n${run.stderr}`
    .split("\n")
    .filter((line) => /[A-Za-z]/.test(line));
}

/** A refusal: exit 1, the message on the first text line, no stack or value. */
function expectRefusal(
  run: CliRun,
  expected: string,
  opts: { readonly lines: number }
): void {
  expect(run.exitCode).toBe(1);
  const lines = textLines(run);
  expect(lines).toHaveLength(opts.lines);
  expect(lines[0]).toContain(expected);
  const output = `${run.stdout}${run.stderr}`;
  expect(output).not.toMatch(/\bat\s.*\.ts:\d+/);
  expect(output).not.toContain(REPO_ROOT);
  expect(output).not.toContain(NEW_VALUE);
  expect(output).not.toContain(KEPT_VALUE);
}

async function hackDirEntries(repo: Repo): Promise<string[]> {
  return (await readdir(repo.projectDir)).sort();
}

const LEGACY_BASE_ENTRIES = [
  PROJECT_COMPOSE_FILENAME,
  PROJECT_CONFIG_FILENAME,
].sort();

test("legacy env set refuses a service scope and writes nothing", async () => {
  const repo = await createLegacyRepo();
  for (const extra of [[], ["--secret"]] as const) {
    const run = await runCli({
      repo,
      args: [
        "env",
        "set",
        "NEW_SETTING",
        "--service",
        "api",
        ...extra,
        "--value-stdin",
        "--path",
        repo.projectRoot,
      ],
      stdin: `${NEW_VALUE}\n`,
    });
    // The usage refusal plus the one-line pointer to the command's help.
    expectRefusal(run, LEGACY_ENV_SERVICE_SCOPE_MESSAGE, { lines: 2 });
    expect(textLines(run)[1]).toBe("See `hack env set --help` for usage.");
  }
  expect(await hackDirEntries(repo)).toEqual(LEGACY_BASE_ENTRIES);
  // Neither the plaintext path nor the secret store was reached.
  expect(await lstat(repo.storePath).catch(() => null)).toBeNull();
});

test("legacy env set refuses an invalid scope with the value-free scope message", async () => {
  const repo = await createLegacyRepo();
  const run = await runCli({
    repo,
    args: [
      "env",
      "set",
      "NEW_SETTING",
      "--service",
      BAD_SCOPE_ARGUMENT,
      "--value-stdin",
      "--path",
      repo.projectRoot,
    ],
    stdin: `${NEW_VALUE}\n`,
  });
  // The same closed one-line refusal as in an env-layer project.
  expectRefusal(run, ENV_SCOPE_INVALID_MESSAGE, { lines: 1 });
  expect(`${run.stdout}${run.stderr}`).not.toContain("synthetic-91fa");
  expect(await hackDirEntries(repo)).toEqual(LEGACY_BASE_ENTRIES);
});

test("legacy env set still writes the global value without --service or with --service global", async () => {
  const repo = await createLegacyRepo();
  for (const scopeArgs of [[], ["--service", "global"]] as const) {
    const run = await runCli({
      repo,
      args: [
        "env",
        "set",
        "NEW_SETTING",
        ...scopeArgs,
        "--value-stdin",
        "--path",
        repo.projectRoot,
      ],
      stdin: `${NEW_VALUE}\n`,
    });
    expect(run.exitCode).toBe(0);
    expect(`${run.stdout}${run.stderr}`).not.toContain(NEW_VALUE);
  }
  const dotenv = await readFile(resolve(repo.projectDir, ".env"), "utf8");
  expect(
    dotenv.split("\n").filter((line) => line.startsWith("NEW_SETTING="))
  ).toHaveLength(1);
  // Still legacy: no env layer was created.
  expect(
    (await hackDirEntries(repo)).filter((name) => name.endsWith(".yaml"))
  ).toEqual([]);
});

test("legacy env unset refuses a service scope and keeps the global value", async () => {
  const repo = await createLegacyRepo();
  const envFile = resolve(repo.projectDir, ".env");
  const dotenv = `KEPT_SETTING=${KEPT_VALUE}\n`;
  await writeFile(envFile, dotenv);

  for (const scope of ["api", BAD_SCOPE_ARGUMENT]) {
    const run = await runCli({
      repo,
      args: [
        "env",
        "unset",
        "KEPT_SETTING",
        "--service",
        scope,
        "--path",
        repo.projectRoot,
      ],
    });
    expectRefusal(
      run,
      scope === "api"
        ? LEGACY_ENV_SERVICE_SCOPE_MESSAGE
        : ENV_SCOPE_INVALID_MESSAGE,
      // Only the usage refusal adds a pointer to the command's help.
      { lines: scope === "api" ? 2 : 1 }
    );
    expect(`${run.stdout}${run.stderr}`).not.toContain("synthetic-91fa");
  }
  expect(await readFile(envFile, "utf8")).toBe(dotenv);
  expect(await lstat(repo.storePath).catch(() => null)).toBeNull();
});

type LayerEntry = {
  readonly name: string;
  readonly kind: "dangling-link" | "directory" | "link-to-directory";
};

const UNUSABLE_LAYER_ENTRIES: readonly LayerEntry[] = [
  { name: "hack.env.default.yaml", kind: "dangling-link" },
  { name: "hack.env.staging.yaml", kind: "dangling-link" },
  { name: "hack.env.local.yaml", kind: "link-to-directory" },
  { name: "hack.env.default.yaml", kind: "directory" },
];

async function placeLayerEntry(repo: Repo, entry: LayerEntry): Promise<string> {
  const path = resolve(repo.projectDir, entry.name);
  if (entry.kind === "directory") {
    await mkdir(path);
  } else if (entry.kind === "link-to-directory") {
    // Inside the project: a link leaving it is refused earlier (HACK-1685).
    await mkdir(resolve(repo.projectRoot, "elsewhere"), { recursive: true });
    await symlink(resolve(repo.projectRoot, "elsewhere"), path);
  } else {
    await symlink(resolve(repo.projectDir, "missing-layer.yaml"), path);
  }
  return path;
}

for (const entry of UNUSABLE_LAYER_ENTRIES) {
  test(`env set and unset refuse a ${entry.kind} ${entry.name} instead of falling back to .hack/.env`, async () => {
    const repo = await createLegacyRepo();
    const path = await placeLayerEntry(repo, entry);
    const before = await hackDirEntries(repo);
    const refusal = `E_PATH_CONFLICT: Refusing to choose the env format: ${path} is not a regular file`;

    const set = await runCli({
      repo,
      args: [
        "env",
        "set",
        "NEW_SETTING",
        "--value-stdin",
        "--path",
        repo.projectRoot,
      ],
      stdin: `${NEW_VALUE}\n`,
    });
    expectRefusal(set, refusal, { lines: 1 });

    const unset = await runCli({
      repo,
      args: ["env", "unset", "NEW_SETTING", "--path", repo.projectRoot],
    });
    expectRefusal(unset, refusal, { lines: 1 });
    // Nothing was written and the entry is left as it was.
    expect(await hackDirEntries(repo)).toEqual(before);
    if (entry.kind === "dangling-link") {
      expect(await readlink(path)).toBe(
        resolve(repo.projectDir, "missing-layer.yaml")
      );
    }
    expect(await lstat(repo.storePath).catch(() => null)).toBeNull();
  }, 60_000);
}

for (const entry of UNUSABLE_LAYER_ENTRIES) {
  test(`env list and explain refuse a ${entry.kind} ${entry.name} instead of reading .hack/.env`, async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    const path = await placeLayerEntry(repo, entry);
    const before = await hackDirEntries(repo);
    const refusal = `E_PATH_CONFLICT: Refusing to choose the env format: ${path} is not a regular file`;
    // An overlay layer is read only when that overlay is selected.
    const envArgs =
      entry.name === "hack.env.staging.yaml" ? ["--env", "staging"] : [];

    for (const args of [
      ["env", "list"],
      ["env", "explain", "KEPT_SETTING"],
    ]) {
      const run = await runCli({
        repo,
        args: [...args, ...envArgs, "--path", repo.projectRoot],
      });
      expectRefusal(run, refusal, { lines: 1 });
    }
    expect(await hackDirEntries(repo)).toEqual(before);
  }, 60_000);
}

test("a symlinked overlay that resolves to a regular layer selects the env layers", async () => {
  const repo = await createLegacyRepo();
  const target = resolve(repo.projectRoot, "shared-staging.yaml");
  await writeFile(
    target,
    LAYER.replace("environment: default", "environment: staging")
  );
  await symlink(target, resolve(repo.projectDir, "hack.env.staging.yaml"));
  expect(
    await projectEnvConfigExistsForMutation({ projectDir: repo.projectDir })
  ).toBe(true);

  const run = await runCli({
    repo,
    args: [
      "env",
      "set",
      "NEW_SETTING",
      "--service",
      "api",
      "--value-stdin",
      "--path",
      repo.projectRoot,
    ],
    stdin: `${NEW_VALUE}\n`,
  });
  expect(run.exitCode).toBe(0);
  expect(`${run.stdout}${run.stderr}`).not.toContain(NEW_VALUE);
  // Written to the default env layer, never to the legacy file.
  expect(
    await lstat(resolve(repo.projectDir, ".env")).catch(() => null)
  ).toBeNull();
  const layer = await readFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    "utf8"
  );
  expect(layer).toContain("api:");
  expect(layer).toContain("NEW_SETTING");
});

test("the mutation format check accepts regular layers and refuses unusable entries as closed path conflicts", async () => {
  const legacy = await createLegacyRepo();
  expect(
    await projectEnvConfigExistsForMutation({ projectDir: legacy.projectDir })
  ).toBe(false);

  const modern = await createLegacyRepo();
  await writeFile(resolve(modern.projectDir, "hack.env.default.yaml"), LAYER);
  expect(
    await projectEnvConfigExistsForMutation({ projectDir: modern.projectDir })
  ).toBe(true);

  for (const entry of UNUSABLE_LAYER_ENTRIES) {
    const repo = await createLegacyRepo();
    const path = await placeLayerEntry(repo, entry);
    const error = await projectEnvConfigExistsForMutation({
      projectDir: repo.projectDir,
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(ProjectEnvLayerPathConflictError);
    expect(error).toBeInstanceOf(HackCliError);
    const conflict = error as ProjectEnvLayerPathConflictError;
    expect(conflict.code).toBe("E_PATH_CONFLICT");
    expect(conflict.path).toBe(path);
    expect(conflict.message.split("\n")).toHaveLength(1);
  }
});

const INVALID_LAYERS = [
  { name: "invalid YAML", text: `${LAYER}version: [\n` },
  {
    name: "a scope name with a line break",
    text: `${LAYER}  "bad\\nscope synthetic-91fa": {}\n`,
  },
] as const;

for (const logger of ["console", "clack", "gum"] as const) {
  test(`env list and explain on an invalid layer print one line with HACK_LOGGER=${logger}`, async () => {
    const repo = await createLegacyRepo();
    const file = resolve(repo.projectDir, "hack.env.default.yaml");
    for (const invalid of INVALID_LAYERS) {
      await writeFile(file, invalid.text);
      for (const args of [
        ["env", "list"],
        ["env", "explain", "KEPT_SETTING"],
      ]) {
        const run = await runCli({
          repo,
          args: [...args, "--path", repo.projectRoot],
          logger,
        });
        expectRefusal(run, `Failed to parse ${file}:`, { lines: 1 });
        expect(`${run.stdout}${run.stderr}`).not.toContain("synthetic-91fa");
      }
      expect(await readFile(file, "utf8")).toBe(invalid.text);
    }
  }, 60_000);
}

test("an invalid layer read is a closed error with a value-free scope reason", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    INVALID_LAYERS[1].text
  );
  const error = await resolveProjectEnvConfig({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    envName: null,
    serviceNames: ["api"],
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(ClosedCliError);
  const message = (error as Error).message;
  expect(message).toContain("Invalid env scope name");
  expect(message).not.toContain("synthetic-91fa");
  expect(message.split("\n")).toHaveLength(1);
});

const BASE_ONLY_VALUE = ["synthetic", "base", "5b19"].join("-");
const STAGING_VALUE = ["synthetic", "staging", "a3e7"].join("-");

/** Parsed `values` of one env layer file. */
async function readLayerValues(
  repo: Repo,
  name: string
): Promise<Record<string, Record<string, unknown>>> {
  const parsed = YAML.parse(
    await readFile(resolve(repo.projectDir, name), "utf8")
  ) as { values: Record<string, Record<string, unknown>> };
  return parsed.values;
}

/** The migration `hack doctor --migrate-env-config` runs (HACK-1370). */
async function migrateLegacyRepo(
  repo: Repo,
  opts: { readonly migrateUndeclaredDotenv?: boolean }
): Promise<LegacyProjectEnvMigration> {
  return await migrateLegacyProjectEnv({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    projectName: "env-legacy-scope",
    serviceNames: ["api"],
    materialize: false,
    ...opts,
  });
}

async function serviceScopedSet(repo: Repo): Promise<CliRun> {
  return await runCli({
    repo,
    args: [
      "env",
      "set",
      "NEW_SETTING",
      "--service",
      "api",
      "--value-stdin",
      "--path",
      repo.projectRoot,
    ],
    stdin: `${NEW_VALUE}\n`,
  });
}

test("the migration the refusal names converts a project with only .hack/.env, and a service-scoped set then works", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\nSHARED_SETTING=${BASE_ONLY_VALUE}\n`
  );
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `KEPT_SETTING=${KEPT_VALUE}\nSHARED_SETTING=${STAGING_VALUE}\n`
  );
  const configPath = resolve(repo.projectDir, PROJECT_CONFIG_FILENAME);
  const configBefore = await readFile(configPath, "utf8");
  expectRefusal(
    await serviceScopedSet(repo),
    LEGACY_ENV_SERVICE_SCOPE_MESSAGE,
    { lines: 2 }
  );

  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
  // Machine-local layers first, then the tracked layers that switch format.
  expect(migrated.wroteFiles).toEqual([
    resolve(repo.projectDir, "hack.env.local.yaml"),
    resolve(repo.projectDir, "hack.env.staging.local.yaml"),
    resolve(repo.projectDir, "hack.env.default.yaml"),
    resolve(repo.projectDir, "hack.env.staging.yaml"),
  ]);
  // Every base entry is a machine-local global value; the overlay keeps only
  // what differs. The tracked layers hold no values.
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { KEPT_SETTING: KEPT_VALUE, SHARED_SETTING: BASE_ONLY_VALUE },
  });
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { SHARED_SETTING: STAGING_VALUE },
  });
  expect(await readLayerValues(repo, "hack.env.default.yaml")).toEqual({
    global: {},
  });
  expect(await readLayerValues(repo, "hack.env.staging.yaml")).toEqual({
    global: {},
  });
  // The resolved env still carries every value.
  const resolved = await resolveProjectEnvConfig({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    envName: "staging",
    serviceNames: ["api"],
  });
  expect(resolved?.globalEnv).toEqual({
    KEPT_SETTING: KEPT_VALUE,
    SHARED_SETTING: STAGING_VALUE,
  });
  // Without a contract nothing names secret-backend values: the project config
  // and its secret backend store are left alone and never offered for cleanup.
  expect(migrated.updatedProjectConfig).toBe(false);
  expect(await readFile(configPath, "utf8")).toBe(configBefore);
  // Compose still lists these, so they wait for the Compose repair before cleanup.
  expect(migrated.blockedCleanupCandidates).toEqual([
    resolve(repo.projectDir, ".env"),
    resolve(repo.projectDir, ".env.staging"),
  ]);
  expect(migrated.cleanupCandidates).toEqual([]);

  // The refusal no longer applies: the set lands in the api scope.
  const run = await serviceScopedSet(repo);
  expect(run.exitCode).toBe(0);
  expect(`${run.stdout}${run.stderr}`).not.toContain(NEW_VALUE);
  const values = await readLayerValues(repo, "hack.env.default.yaml");
  expect(values.global).toEqual({});
  expect(Object.keys(values.api ?? {})).toEqual(["NEW_SETTING"]);
  expect(await lstat(repo.storePath).catch(() => null)).toBeNull();
}, 60_000);

const PASSWORD_VALUE = ["synthetic", "db", "password", "e8a1"].join("-");
const STRIPE_VALUE = ["sk", "test", "synthetic", "4f0c9b"].join("_");

async function git(opts: {
  readonly repo: Repo;
  readonly args: readonly string[];
}): Promise<string> {
  const proc = Bun.spawn(["git", "-C", opts.repo.projectRoot, ...opts.args], {
    env: fixtureGitEnv({ env: { HOME: opts.repo.root } }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    proc.exited,
  ]);
  expect(exitCode).toBe(0);
  return stdout;
}

test("the migration keeps secret-shaped values from the gitignored .hack/.env out of every file git would commit", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await git({ repo, args: ["init", "-q"] });
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `DATABASE_PASSWORD=${PASSWORD_VALUE}\nSTRIPE_SECRET_KEY=${STRIPE_VALUE}\n`
  );
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `STRIPE_SECRET_KEY=${STRIPE_VALUE}-staging\n`
  );

  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.wroteFiles).toContain(
    resolve(repo.projectDir, "hack.env.default.yaml")
  );
  // Every file git would add (tracked or untracked, not ignored) is free of
  // the values; the machine-local layers that hold them are ignored.
  const committable = (
    await git({
      repo,
      args: ["ls-files", "--cached", "--others", "--exclude-standard"],
    })
  )
    .split("\n")
    .filter((line) => line.length > 0);
  expect(committable).toContain(".hack/hack.env.default.yaml");
  expect(committable).toContain(".hack/hack.env.staging.yaml");
  expect(committable).not.toContain(".hack/hack.env.local.yaml");
  expect(committable).not.toContain(".hack/hack.env.staging.local.yaml");
  // The legacy overlay input itself is outside the managed ignore block; the
  // migration only reads it (and offers it for cleanup).
  for (const path of committable.filter(
    (entry) => entry !== ".hack/.env.staging"
  )) {
    const text = await readFile(resolve(repo.projectRoot, path), "utf8");
    expect(text).not.toContain(PASSWORD_VALUE);
    expect(text).not.toContain(STRIPE_VALUE);
  }
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: {
      DATABASE_PASSWORD: PASSWORD_VALUE,
      STRIPE_SECRET_KEY: STRIPE_VALUE,
    },
  });
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { STRIPE_SECRET_KEY: `${STRIPE_VALUE}-staging` },
  });
}, 60_000);

/** The legacy files and the .hack entries, to prove a refusal wrote nothing. */
async function legacySnapshot(repo: Repo): Promise<{
  readonly entries: readonly string[];
  readonly files: Readonly<Record<string, string>>;
}> {
  const entries = await hackDirEntries(repo);
  const files: Record<string, string> = {};
  for (const name of entries.filter((entry) => entry.startsWith(".env"))) {
    files[name] = await readFile(resolve(repo.projectDir, name), "utf8");
  }
  return { entries, files };
}

async function expectMigrationRefusal(opts: {
  readonly repo: Repo;
  readonly code: LegacyDotenvMigrationRefusalError["code"];
  readonly reason: string;
  readonly hidden: readonly string[];
}): Promise<void> {
  const before = await legacySnapshot(opts.repo);
  const error = await migrateLegacyRepo(opts.repo, {
    migrateUndeclaredDotenv: true,
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  const refusal = error as LegacyDotenvMigrationRefusalError;
  expect(refusal.code).toBe(opts.code);
  expect(refusal.message).toContain(opts.reason);
  expect(refusal.message).toContain("The legacy files are kept.");
  expect(refusal.message.split("\n")).toHaveLength(1);
  for (const hidden of opts.hidden) {
    expect(refusal.message).not.toContain(hidden);
  }
  expect(await legacySnapshot(opts.repo)).toEqual(before);
}

test("the migration refuses keys an env layer cannot hold, counting them without showing keys or values", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `GOOD_KEY=${KEPT_VALUE}\nnode_env=${BASE_ONLY_VALUE}\nexport OTHER=${STAGING_VALUE}\n`
  );
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `GOOD_KEY=${NEW_VALUE}\nlower_case=${NEW_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: "2 keys in .env, 1 key in .env.staging do not",
    hidden: [
      "node_env",
      "export OTHER",
      "lower_case",
      KEPT_VALUE,
      BASE_ONLY_VALUE,
      STAGING_VALUE,
      NEW_VALUE,
    ],
  });
});

for (const name of [".env.default", ".env.local", ".env.staging.local"]) {
  test(`the migration refuses a legacy ${name}, whose layer would not be an overlay`, async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    await writeFile(
      resolve(repo.projectDir, name),
      `SHARED_SETTING=${STAGING_VALUE}\n`
    );
    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: `${JSON.stringify(name)} would become the default or a machine-local env layer`,
      hidden: [KEPT_VALUE, STAGING_VALUE],
    });
  });
}

test("the migration refuses a machine-local target that git tracks", async () => {
  const repo = await createLegacyRepo();
  await git({ repo, args: ["init", "-q"] });
  const localPath = resolve(repo.projectDir, "hack.env.local.yaml");
  await writeFile(localPath, LAYER);
  await git({ repo, args: ["add", "-f", ".hack/hack.env.local.yaml"] });
  // Still in the index, gone from the working tree.
  await rm(localPath);
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_PATH_CONFLICT",
    reason: `git tracks the machine-local env layer ${localPath}`,
    hidden: [KEPT_VALUE],
  });
}, 60_000);

test("the migration refuses existing layer entries and never writes through or replaces them", async () => {
  // A symlinked overlay counts as an existing env layer: refused, and the
  // link target keeps its content.
  const linked = await createLegacyRepo();
  await writeFile(resolve(linked.projectDir, ".env"), `OWNED=${KEPT_VALUE}\n`);
  await writeFile(
    resolve(linked.projectDir, ".env.staging"),
    `OWNED=${STAGING_VALUE}\n`
  );
  const target = resolve(linked.projectRoot, "linked-staging.yaml");
  const targetText = LAYER.replace(
    "environment: default",
    "environment: staging"
  );
  await writeFile(target, targetText);
  await symlink(target, resolve(linked.projectDir, "hack.env.staging.yaml"));
  await expectMigrationRefusal({
    repo: linked,
    code: "E_PATH_CONFLICT",
    reason: "Replace symlinked env layers with regular files",
    hidden: [KEPT_VALUE, STAGING_VALUE],
  });
  expect(await readFile(target, "utf8")).toBe(targetText);

  // A dangling default layer is a path conflict, and stays a symlink.
  const dangling = await createLegacyRepo();
  await writeFile(
    resolve(dangling.projectDir, ".env"),
    `OWNED=${KEPT_VALUE}\n`
  );
  const path = await placeLayerEntry(dangling, {
    name: "hack.env.default.yaml",
    kind: "dangling-link",
  });
  const before = await legacySnapshot(dangling);
  const error = await migrateLegacyRepo(dangling, {
    migrateUndeclaredDotenv: true,
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(ProjectEnvLayerPathConflictError);
  expect((error as ProjectEnvLayerPathConflictError).path).toBe(path);
  expect((await lstat(path)).isSymbolicLink()).toBe(true);
  expect(await legacySnapshot(dangling)).toEqual(before);
});

test("an explicit migration of a project with no legacy env file switches it to an empty default layer", async () => {
  const repo = await createLegacyRepo();
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
  expect(migrated.wroteFiles).toEqual([
    resolve(repo.projectDir, "hack.env.default.yaml"),
  ]);
  expect(migrated.cleanupCandidates).toEqual([]);
  expect(await readLayerValues(repo, "hack.env.default.yaml")).toEqual({
    global: {},
  });
  const run = await serviceScopedSet(repo);
  expect(run.exitCode).toBe(0);
  const values = await readLayerValues(repo, "hack.env.default.yaml");
  expect(Object.keys(values.api ?? {})).toEqual(["NEW_SETTING"]);
}, 60_000);

test("the implicit migrations other commands run still need the hack.env.json contract", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const before = await hackDirEntries(repo);
  const migrated = await migrateLegacyRepo(repo, {});
  expect(migrated.legacyDetected).toBe(false);
  expect(migrated.wroteFiles).toEqual([]);
  expect(await hackDirEntries(repo)).toEqual(before);
});

test("the contract migration refuses a dangling default layer and never replaces it", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.json"),
    `${JSON.stringify({
      version: 1,
      vars: [{ key: "KEPT_SETTING", source: "plain_env", required: false }],
    })}\n`
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const path = await placeLayerEntry(repo, {
    name: "hack.env.default.yaml",
    kind: "dangling-link",
  });
  const before = await hackDirEntries(repo);
  const error = await migrateLegacyRepo(repo, {}).catch(
    (caught: unknown) => caught
  );
  expect(error).toBeInstanceOf(ProjectEnvLayerPathConflictError);
  expect((error as ProjectEnvLayerPathConflictError).path).toBe(path);
  expect(await readlink(path)).toBe(
    resolve(repo.projectDir, "missing-layer.yaml")
  );
  expect(await hackDirEntries(repo)).toEqual(before);

  // A linked regular overlay means env layers are in use: nothing is migrated.
  await rm(path);
  const target = resolve(repo.projectRoot, "shared-staging.yaml");
  await writeFile(
    target,
    LAYER.replace("environment: default", "environment: staging")
  );
  await symlink(target, resolve(repo.projectDir, "hack.env.staging.yaml"));
  const linked = await hackDirEntries(repo);
  const migrated = await migrateLegacyRepo(repo, {});
  expect(migrated.legacyDetected).toBe(false);
  expect(migrated.wroteFiles).toEqual([]);
  expect(await hackDirEntries(repo)).toEqual(linked);
});

test("doctor and project metadata report a dangling default layer instead of the legacy format", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const path = await placeLayerEntry(repo, {
    name: "hack.env.default.yaml",
    kind: "dangling-link",
  });
  const refusal = `Refusing to choose the env format: ${path} is not a regular file`;

  const meta = await resolveEnvMeta({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    composeFile: resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    projectName: "env-legacy-scope",
  });
  expect(meta.contractParseError).toContain(refusal);
  expect(meta.vars).toEqual([]);

  const run = await runCli({
    repo,
    args: ["doctor", "--json", "--path", repo.projectRoot],
  });
  expect(`${run.stdout}${run.stderr}`).not.toContain(KEPT_VALUE);
  const checks = (
    JSON.parse(run.stdout) as {
      readonly data: {
        readonly checks: readonly {
          readonly id: string;
          readonly status: string;
          readonly detail: string;
        }[];
      };
    }
  ).data.checks;
  const envMode = checks.find((check) => check.id === "env mode");
  expect(envMode?.status).toBe("error");
  expect(envMode?.detail).toContain(refusal);
  expect(await readlink(path)).toBe(
    resolve(repo.projectDir, "missing-layer.yaml")
  );
}, 120_000);

const RUNS_AS_ROOT = (process.geteuid?.() ?? process.getuid?.() ?? -1) === 0;

test.skipIf(RUNS_AS_ROOT)(
  "env list and explain refuse an unreadable default layer with one closed line",
  async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    const file = resolve(repo.projectDir, "hack.env.default.yaml");
    await writeFile(file, LAYER);
    await chmod(file, 0o000);
    try {
      for (const args of [
        ["env", "list"],
        ["env", "explain", "KEPT_SETTING"],
      ]) {
        const run = await runCli({
          repo,
          args: [...args, "--path", repo.projectRoot],
        });
        expectRefusal(run, `Cannot read the env layer ${file}.`, {
          lines: 1,
        });
      }
    } finally {
      await chmod(file, 0o600);
    }
    expect(await readFile(file, "utf8")).toBe(LAYER);
  },
  60_000
);

test("the migration refuses a legacy .env.<name> whose name is not an overlay name", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  // A control character in a file name must not break the one-line refusal.
  for (const name of [".env.staging.old", ".env.Prod", ".env.bad\nname"]) {
    await writeFile(
      resolve(repo.projectDir, name),
      `SHARED_SETTING=${STAGING_VALUE}\n`
    );
  }
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '".env.bad\\nname", ".env.Prod", ".env.staging.old" in',
    hidden: [KEPT_VALUE, STAGING_VALUE],
  });
});

test("the migration leaves template and backup copies alone and never offers a git-tracked legacy file for cleanup", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await git({ repo, args: ["init", "-q"] });
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const staging = resolve(repo.projectDir, ".env.staging");
  await writeFile(staging, `KEPT_SETTING=${STAGING_VALUE}\n`);
  await git({ repo, args: ["add", "-f", ".hack/.env.staging"] });
  const copies: Record<string, string> = {
    ".env.example": "KEPT_SETTING=placeholder\n",
    ".env.bak": `KEPT_SETTING=${BASE_ONLY_VALUE}\n`,
  };
  for (const [name, text] of Object.entries(copies)) {
    await writeFile(resolve(repo.projectDir, name), text);
  }

  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  // The tracked overlay is migrated, but only the untracked .env is offered.
  expect(migrated.migratedOverlays).toEqual(["staging"]);
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { KEPT_SETTING: STAGING_VALUE },
  });
  // Compose still lists these, so they wait for the Compose repair before cleanup.
  expect(migrated.blockedCleanupCandidates).toEqual([
    resolve(repo.projectDir, ".env"),
  ]);
  for (const [name, text] of Object.entries(copies)) {
    expect(await readFile(resolve(repo.projectDir, name), "utf8")).toBe(text);
  }
  const entries = await hackDirEntries(repo);
  expect(entries).not.toContain("hack.env.example.yaml");
  expect(entries).not.toContain("hack.env.bak.yaml");
}, 60_000);

test.skipIf(RUNS_AS_ROOT)(
  "the migration refuses an unreadable legacy file instead of migrating it as empty",
  async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    const staging = resolve(repo.projectDir, ".env.staging");
    await writeFile(staging, `KEPT_SETTING=${STAGING_VALUE}\n`);
    await chmod(staging, 0o000);
    const before = await hackDirEntries(repo);
    try {
      const error = await migrateLegacyRepo(repo, {
        migrateUndeclaredDotenv: true,
      }).catch((caught: unknown) => caught);
      expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
      const refusal = error as LegacyDotenvMigrationRefusalError;
      expect(refusal.code).toBe("E_PERMISSION");
      expect(refusal.message).toContain(`${staging} exists but cannot be read`);
      expect(refusal.message).not.toContain(KEPT_VALUE);
      expect(await hackDirEntries(repo)).toEqual(before);
    } finally {
      await chmod(staging, 0o600);
    }
    expect(await readFile(staging, "utf8")).toBe(
      `KEPT_SETTING=${STAGING_VALUE}\n`
    );
  }
);

test.skipIf(RUNS_AS_ROOT)(
  "the migration refuses when a read-only .hack/.gitignore leaves the machine-local layer unignored",
  async () => {
    const repo = await createLegacyRepo();
    await git({ repo, args: ["init", "-q"] });
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    const gitignore = resolve(repo.projectDir, ".gitignore");
    await writeFile(gitignore, "# no managed block\n");
    await chmod(gitignore, 0o444);
    try {
      await expectMigrationRefusal({
        repo,
        code: "E_PATH_CONFLICT",
        reason: `git does not ignore the machine-local env layer ${resolve(repo.projectDir, "hack.env.local.yaml")}`,
        hidden: [KEPT_VALUE],
      });
    } finally {
      await chmod(gitignore, 0o644);
    }
  },
  60_000
);

test("the migration creates machine-local layers as private 0600 files", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `KEPT_SETTING=${STAGING_VALUE}\n`
  );
  const previous = process.umask(0o022);
  try {
    await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  } finally {
    process.umask(previous);
  }
  for (const name of ["hack.env.local.yaml", "hack.env.staging.local.yaml"]) {
    const mode = (await lstat(resolve(repo.projectDir, name))).mode & 0o777;
    expect({ name, mode }).toEqual({ name, mode: 0o600 });
  }
});

test("the migration carries a symlinked legacy overlay's values and refuses one it cannot read", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const target = resolve(repo.projectDir, "shared-staging.env");
  const targetText = `KEPT_SETTING=${KEPT_VALUE}-linked\n`;
  await writeFile(target, targetText);
  const link = resolve(repo.projectDir, ".env.staging");
  await symlink(target, link);

  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.migratedOverlays).toContain("staging");
  expect(
    await readFile(
      resolve(repo.projectDir, "hack.env.staging.local.yaml"),
      "utf8"
    )
  ).toContain(`${KEPT_VALUE}-linked`);
  // Compose still lists it, so it waits for the Compose repair before cleanup.
  expect(migrated.blockedCleanupCandidates).toContain(link);
  expect(await readFile(target, "utf8")).toBe(targetText);

  for (const place of [
    (root: string) => resolve(root, "missing"),
    // A link to a directory inside .hack: reading it fails.
    (root: string) => resolve(root, "repo", ".hack"),
  ]) {
    const unusable = await createLegacyRepo();
    await symlink(
      place(unusable.root),
      resolve(unusable.projectDir, ".env.staging")
    );
    const before = await hackDirEntries(unusable);
    const error = await migrateLegacyRepo(unusable, {
      migrateUndeclaredDotenv: true,
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
    expect((error as LegacyDotenvMigrationRefusalError).code).toBe(
      "E_PERMISSION"
    );
    expect(await hackDirEntries(unusable)).toEqual(before);
  }
});

test("the migration refuses when Compose uses a legacy file it would leave out", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  api:\n    image: alpine:3.20\n    env_file: .env.sample\n"
  );
  await writeFile(
    resolve(repo.projectDir, ".env.sample"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: 'Compose env_file uses ".env.sample"',
    hidden: [KEPT_VALUE],
  });
});

test("the migration refuses when Compose uses an overlay a launch would not select", async () => {
  const repo = await createLegacyRepo();
  const compose = resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME);
  await writeFile(
    compose,
    "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, .env.staging]\n"
  );
  await writeFile(resolve(repo.projectDir, ".env"), "SHARED=base\n");
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `SHARED=base\nKEPT_SETTING=${KEPT_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: 'Compose env_file uses ".env.staging"',
    hidden: [KEPT_VALUE],
  });

  // Selected by default, every launch still gets the values.
  await writeFile(
    resolve(repo.projectDir, "hack.config.json"),
    `${JSON.stringify({ env: { defaultOverlay: "staging" } })}\n`
  );
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.migratedOverlays).toContain("staging");
  const resolved = await resolveProjectEnvConfig({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    serviceNames: ["api"],
  });
  if (!resolved) {
    throw new Error("expected env layers");
  }
  expect(
    selectProjectEnvValues({ resolved, scopeName: "api" }).KEPT_SETTING
  ).toBe(KEPT_VALUE);
});

test("the migration accepts a Compose overlay that adds nothing to the base", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, .env.staging]\n"
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.migratedOverlays).toContain("staging");
  const resolved = await resolveProjectEnvConfig({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    serviceNames: ["api"],
  });
  if (!resolved) {
    throw new Error("expected env layers");
  }
  expect(
    selectProjectEnvValues({ resolved, scopeName: "api" }).KEPT_SETTING
  ).toBe(KEPT_VALUE);
});

test("after the migration, a migrated key's service override takes effect only with --local", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  const apiValue = async (): Promise<string | undefined> => {
    const resolved = await resolveProjectEnvConfig({
      projectRoot: repo.projectRoot,
      projectDir: repo.projectDir,
      serviceNames: ["api"],
    });
    if (!resolved) {
      throw new Error("expected env layers");
    }
    return selectProjectEnvValues({ resolved, scopeName: "api" }).KEPT_SETTING;
  };
  const set = async (extra: readonly string[]): Promise<void> => {
    const run = await runCli({
      repo,
      args: [
        "env",
        "set",
        "KEPT_SETTING",
        "--service",
        "api",
        ...extra,
        "--value-stdin",
        "--path",
        repo.projectRoot,
      ],
      stdin: `${NEW_VALUE}\n`,
    });
    expect(run.exitCode).toBe(0);
  };

  await set([]);
  expect(await apiValue()).toBe(KEPT_VALUE);
  await set(["--local"]);
  expect(await apiValue()).toBe(NEW_VALUE);
}, 60_000);

test("the migration refuses when a Compose environment value would lose precedence to a migrated .env value", async () => {
  const repo = await createLegacyRepo();
  const composeLegacyPort = ["3", "000"].join("");
  const composeExplicitPort = ["4", "000"].join("");
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    `services:\n  api:\n    image: alpine:3.20\n    env_file: .env\n    environment:\n      PORT: "${composeExplicitPort}"\n  worker:\n    image: alpine:3.20\n    env_file: .env\n    environment:\n      - OTHER=1\n`
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `PORT=${composeLegacyPort}\nKEPT_SETTING=${KEPT_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason:
      'Compose environment sets "PORT" in "api", which the legacy .env files also set',
    hidden: [composeLegacyPort, composeExplicitPort, KEPT_VALUE],
  });

  // Without the overlapping key the same shape migrates.
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { KEPT_SETTING: KEPT_VALUE },
  });
});

test("the .env-only migration refuses a legacy symlink that leaves .hack", async () => {
  for (const link of [".env", ".env.staging"]) {
    const repo = await createLegacyRepo();
    const target = resolve(repo.projectRoot, ".env");
    await writeFile(target, `KEPT_SETTING=${KEPT_VALUE}\n`);
    await symlink(target, resolve(repo.projectDir, link));
    await expectMigrationRefusal({
      repo,
      code: "E_PATH_CONFLICT",
      reason: `"${link}" is a symlink to a file outside .hack`,
      hidden: [KEPT_VALUE],
    });
  }
});

test("the contract migration does not copy a symlinked overlay's values into a tracked layer", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.json"),
    `${JSON.stringify({
      version: 1,
      vars: [{ key: "KEPT_SETTING", source: "plain_env", required: false }],
    })}\n`
  );
  await writeFile(resolve(repo.projectDir, ".env"), "OTHER=1\n");
  const target = resolve(repo.projectRoot, ".env");
  await writeFile(target, `KEPT_SETTING=${KEPT_VALUE}\n`);
  await symlink(target, resolve(repo.projectDir, ".env.staging"));

  const migrated = await migrateLegacyRepo(repo, {});
  expect(migrated.migratedOverlays).not.toContain("staging");
  expect(
    await lstat(resolve(repo.projectDir, "hack.env.staging.yaml")).catch(
      () => null
    )
  ).toBeNull();
  for (const name of await readdir(repo.projectDir)) {
    if (name.startsWith("hack.env.") && name.endsWith(".yaml")) {
      expect(
        await readFile(resolve(repo.projectDir, name), "utf8")
      ).not.toContain(KEPT_VALUE);
    }
  }
});

test("the migration refuses when another Compose env_file sets a migrated key", async () => {
  const repo = await createLegacyRepo();
  const legacyPort = ["3", "000"].join("");
  const servicePort = ["4", "000"].join("");
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  api:\n    image: alpine:3.20\n    env_file:\n      - .env\n      - service.env\n      - path: absent.env\n        required: false\n"
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `PORT=${legacyPort}\nKEPT_SETTING=${KEPT_VALUE}\n`
  );
  const serviceEnv = resolve(repo.projectDir, "service.env");
  await writeFile(serviceEnv, `PORT=${servicePort}\n`);
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: 'Compose env_file sets "PORT" ("service.env" in "api")',
    hidden: [legacyPort, servicePort, KEPT_VALUE],
  });

  // With no shared key, the same shape migrates.
  await writeFile(serviceEnv, "SERVICE_ONLY=1\n");
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
});

test("the migration refuses when only some Compose services list a legacy file", async () => {
  const repo = await createLegacyRepo();
  const compose = resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME);
  await writeFile(
    compose,
    "services:\n  api:\n    image: alpine:3.20\n    env_file: .env\n  worker:\n    image: alpine:3.20\n"
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '"worker" does not list ".env" in env_file',
    hidden: [KEPT_VALUE],
  });

  // Once every service lists it, none receives anything new.
  await writeFile(
    compose,
    "services:\n  api:\n    image: alpine:3.20\n    env_file: .env\n  worker:\n    image: alpine:3.20\n    env_file: [.env]\n"
  );
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { KEPT_SETTING: KEPT_VALUE },
  });
});

test("the migration refuses a legacy overlay only some services list, and accepts one that adds nothing", async () => {
  const repo = await createLegacyRepo();
  const compose = resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME);
  await writeFile(
    resolve(repo.projectDir, "hack.config.json"),
    `${JSON.stringify({ env: { defaultOverlay: "staging" } })}\n`
  );
  await writeFile(
    compose,
    "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, .env.staging]\n  worker:\n    image: alpine:3.20\n    env_file: .env\n"
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const overlay = resolve(repo.projectDir, ".env.staging");
  await writeFile(overlay, `KEPT_SETTING=${KEPT_VALUE}-staging\n`);
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '"worker" does not list ".env.staging" in env_file',
    hidden: [KEPT_VALUE],
  });

  await writeFile(overlay, `KEPT_SETTING=${KEPT_VALUE}\n`);
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
});

test("the migration refuses a legacy file no service lists, whose values only feed Compose interpolation", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  db:\n    image: alpine:3.20\n    command: serve --password ${KEPT_SETTING}\n  third_party:\n    image: alpine:3.20\n"
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '"db", "third_party" do not list ".env" in env_file',
    hidden: [KEPT_VALUE],
  });
  expect(await readFile(resolve(repo.projectDir, ".env"), "utf8")).toContain(
    KEPT_VALUE
  );
});

for (const entry of [
  "PORT: ${PORT}",
  "PORT: $PORT",
  "PORT: ${PORT:-1}",
  "PORT: ${PORT-1}",
  "PORT: ${PORT:?required}",
  "PORT: ${OTHER}",
  "PORT: ${PORT:-${OTHER}}",
  "PORT:",
]) {
  test(`a Compose environment entry "${entry}" stays a conflict`, async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
      `services:\n  api:\n    image: alpine:3.20\n    env_file: .env\n    environment:\n      ${entry}\n`
    );
    await writeFile(resolve(repo.projectDir, ".env"), "PORT=2\n");
    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: 'Compose environment sets "PORT" in "api"',
      hidden: [],
    });
  });
}

for (const line of [
  `PORT=3000 # ${KEPT_VALUE}`,
  `PORT=${KEPT_VALUE}$OTHER`,
  `PORT="${KEPT_VALUE}\${OTHER}"`,
]) {
  test(`the migration refuses a line Compose reads differently: ${line.slice(0, 7)}`, async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
      "services:\n  api:\n    image: alpine:3.20\n    env_file: .env\n"
    );
    await writeFile(resolve(repo.projectDir, ".env"), `${line}\n`);
    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: "Compose reads 1 line in .env differently from Hack",
      hidden: [KEPT_VALUE],
    });
  });
}

test("the migration keeps values Compose and Hack read the same", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    [
      "# a comment with $ and # in it",
      `SINGLE='${KEPT_VALUE}$literal # kept'`,
      `QUOTED="${KEPT_VALUE} # kept"`,
      `FRAGMENT=${KEPT_VALUE}#kept`,
      "",
    ].join("\n")
  );
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: {
      SINGLE: `${KEPT_VALUE}$literal # kept`,
      QUOTED: `${KEPT_VALUE} # kept`,
      FRAGMENT: `${KEPT_VALUE}#kept`,
    },
  });
});

test("the migration refuses a service that gains keys from a file only another service lists as an identical overlay", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  api:\n    image: alpine:3.20\n    env_file: .env.staging\n  worker:\n    image: alpine:3.20\n"
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '"worker" lists no legacy file that sets "KEPT_SETTING"',
    hidden: [KEPT_VALUE],
  });
});

const UNCHECKABLE_COMPOSE: readonly (readonly [string, string, string])[] = [
  [
    "a service extends",
    "services:\n  api:\n    image: alpine:3.20\n    extends: {file: base.yml, service: b}\n  worker:\n    image: alpine:3.20\n",
    'extends in "api"',
  ],
  [
    "a top-level include",
    "include:\n  - other.yml\nservices:\n  worker:\n    image: alpine:3.20\n",
    "top-level include",
  ],
  [
    "a variable env_file path",
    "services:\n  api:\n    image: alpine:3.20\n    env_file: ${D:-.}/.env\n  worker:\n    image: alpine:3.20\n",
    'a variable env_file path in "api"',
  ],
  [
    "a repeated env_file entry",
    "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env.staging, .env, .env.staging]\n",
    'a repeated env_file entry in "api"',
  ],
  [
    "the same file spelled twice in env_file",
    "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, ./.env]\n",
    'a repeated env_file entry in "api"',
  ],
  [
    "a home-relative env_file path",
    "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, ~/x.env]\n",
    'a home-relative env_file path in "api"',
  ],
  [
    "a !reset tag",
    "services:\n  api:\n    image: alpine:3.20\n    env_file: !reset [.env]\n",
    "a !reset or !override tag",
  ],
  [
    "an !override tag",
    "services:\n  api:\n    image: alpine:3.20\n    env_file: !override [.env]\n",
    "a !reset or !override tag",
  ],
  [
    "an env_file format",
    "services:\n  api:\n    image: alpine:3.20\n    env_file:\n      - path: .env\n        format: raw\n",
    'an env_file format in "api"',
  ],
];

for (const [name, compose, reason] of UNCHECKABLE_COMPOSE) {
  test(`the migration refuses ${name} it cannot check`, async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
      compose
    );
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason,
      hidden: [KEPT_VALUE],
    });
  });
}

test("the migration accepts every path spelling of a listed legacy file", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  api:\n    image: alpine:3.20\n    env_file: ./.env\n  worker:\n    image: alpine:3.20\n    env_file:\n      - path: ../.hack/.env\n        required: false\n"
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
});

for (const [name, link, config] of [
  [".hack/.env", ".env", null],
  ["a default overlay", ".env.staging", "staging"],
] as const) {
  test(`the contract migration refuses ${name} linked out of .hack before writing`, async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, "hack.env.json"),
      `${JSON.stringify({
        version: 1,
        vars: [{ key: "KEPT_SETTING", source: "plain_env", required: false }],
      })}\n`
    );
    if (config) {
      await writeFile(
        resolve(repo.projectDir, PROJECT_CONFIG_FILENAME),
        `${JSON.stringify({ name: "env-legacy-scope", dev_host: "env-legacy-scope.hack", env: { defaultOverlay: config } })}\n`
      );
    }
    const target = resolve(repo.projectRoot, ".env");
    await writeFile(target, `KEPT_SETTING=${KEPT_VALUE}\n`);
    await symlink(target, resolve(repo.projectDir, link));
    const before = await hackDirEntries(repo);
    const error = await migrateLegacyRepo(repo, {}).catch(
      (caught: unknown) => caught
    );
    expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
    expect((error as LegacyDotenvMigrationRefusalError).code).toBe(
      "E_PATH_CONFLICT"
    );
    expect((error as Error).message).toContain(`"${link}" is a symlink`);
    expect((error as Error).message).not.toContain(KEPT_VALUE);
    expect(await hackDirEntries(repo)).toEqual(before);
  });
}

const COMPOSE_READS_DIFFERENTLY: readonly (readonly [string, string])[] = [
  ["a double-quoted escape", `P="${KEPT_VALUE}\\nabc"`],
  ["a double-quoted tab escape", `P="${KEPT_VALUE}\\tz"`],
  ["a multi-line $", `P="${KEPT_VALUE}\n$OTHER"`],
  ["a multi-line escape", `P="${KEPT_VALUE}\nabc\\n"`],
  ["a colon form", `P: ${KEPT_VALUE}`],
  ["a bare key", "P"],
  ["an entry after a single-quoted value", `P='${KEPT_VALUE}' B=2`],
  ["an entry after a double-quoted value", `P="${KEPT_VALUE}" B=2`],
  ["an entry touching a closing quote", `P='${KEPT_VALUE}'B=2`],
  ["a colon entry after a closing quote", `P='${KEPT_VALUE}' B: 2`],
  ["a double backslash in single quotes", `P='${KEPT_VALUE}\\\\b'`],
  ["an escaped quote in single quotes", `P='${KEPT_VALUE}\\'`],
];

for (const [name, content] of COMPOSE_READS_DIFFERENTLY) {
  test(`the migration refuses ${name}`, async () => {
    const repo = await createLegacyRepo();
    await writeFile(resolve(repo.projectDir, ".env"), `${content}\n`);
    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: "Compose reads 1 line in .env differently from Hack",
      hidden: [KEPT_VALUE],
    });
  });
}

test("the migration keeps a multi-line value in single quotes and does not read its lines as entries", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `PEM='${KEPT_VALUE}\nnot an entry $ =\nend'\nAFTER=1\nQUOTED="a\nb"\n`
  );
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: {
      PEM: `${KEPT_VALUE}\nnot an entry $ =\nend`,
      AFTER: "1",
      QUOTED: "a\nb",
    },
  });
});

async function writeDefaultOverlayRepo(opts: {
  readonly compose: string;
  readonly base: string;
  readonly overlay: string;
}): Promise<Repo> {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_CONFIG_FILENAME),
    `${JSON.stringify({ name: "env-legacy-scope", dev_host: "env-legacy-scope.hack", env: { defaultOverlay: "staging" } })}\n`
  );
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    opts.compose
  );
  await writeFile(resolve(repo.projectDir, ".env"), opts.base);
  await writeFile(resolve(repo.projectDir, ".env.staging"), opts.overlay);
  return repo;
}

test("the migration refuses a default overlay no service lists when a service lists the base", async () => {
  const repo = await writeDefaultOverlayRepo({
    compose:
      "services:\n  api:\n    image: alpine:3.20\n    env_file: .env\n  worker:\n    image: alpine:3.20\n    env_file: .env\n",
    base: "A=1\n",
    overlay: `NEW=${KEPT_VALUE}\n`,
  });
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '"api", "worker" do not list ".env.staging" in env_file',
    hidden: [KEPT_VALUE],
  });
});

test("the migration refuses a non-default overlay with its own values that no service lists", async () => {
  const repo = await createLegacyRepo();
  await writeFile(resolve(repo.projectDir, ".env"), "A=1\n");
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `NEW=${KEPT_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '"api" does not list ".env.staging" in env_file',
    hidden: [KEPT_VALUE],
  });
});

test("a checkout whose Compose was already repaired refuses rather than widening its values", async () => {
  const repo = await writeTeammateCheckout();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  api:\n    image: alpine:3.20\n  third_party:\n    image: alpine:3.20\n"
  );
  expect((await unmigratedIn(repo)).keys).toEqual(["KEPT_SETTING"]);
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: 'do not list ".env" in env_file',
    hidden: [KEPT_VALUE],
  });
});

for (const reference of ["${PORT}", "$PORT", "${PORT:-1}"]) {
  test(`the migration refuses ${reference} when the default overlay changes that key`, async () => {
    const repo = await writeDefaultOverlayRepo({
      compose: `services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, .env.staging]\n    command: run ${reference}\n`,
      base: "PORT=2\n",
      overlay: "PORT=3\n",
    });
    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: 'Compose reads "PORT"',
      hidden: [],
    });
  });
}

test("the migration allows interpolating a key the default overlay leaves alone or a longer name", async () => {
  const repo = await writeDefaultOverlayRepo({
    compose:
      "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, .env.staging]\n    command: run ${A} $PORT_EXTRA\n",
    base: "A=1\nPORT=2\n",
    overlay: "A=1\nPORT=3\n",
  });
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
});

test("the migration keeps a comment after a closing quote", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `SPACED='${KEPT_VALUE}' # note\nTOUCHING="${KEPT_VALUE}"#note\n`
  );
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { SPACED: KEPT_VALUE, TOUCHING: KEPT_VALUE },
  });
});

test("a backslash before a single quote cannot hide a later line from the migration", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `Z=1\nA='q\\'\nB='r\nC=$Z\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: "differently from Hack",
    hidden: [],
  });
});

test("the migration does not read a longer interpolated name as the overlay's key", async () => {
  const repo = await writeDefaultOverlayRepo({
    compose:
      "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, .env.staging]\n    command: run ${PORT_X}\n",
    base: "PORT=2\n",
    overlay: "PORT=3\n",
  });
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
});

test("the migration refuses an env_file order that gives a key a different value from the layers", async () => {
  const compose = (order: string) =>
    `services:\n  api:\n    image: alpine:3.20\n    env_file: ${order}\n`;
  const repo = await writeDefaultOverlayRepo({
    compose: compose("[.env.staging, .env]"),
    base: `PORT=${KEPT_VALUE}-base\nSAME=1\n`,
    overlay: `PORT=${KEPT_VALUE}-staging\nSAME=1\n`,
  });
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: 'the order of Compose env_file gives "PORT" in "api"',
    hidden: [KEPT_VALUE],
  });

  // In the order the layers apply, the value is the same before and after.
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    compose("[.env, .env.staging]")
  );
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
});

test("the migration accepts any env_file order when the files agree", async () => {
  const repo = await writeDefaultOverlayRepo({
    compose:
      "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env.staging, .env]\n",
    base: "PORT=1\n",
    overlay: "PORT=1\nONLY=2\n",
  });
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
});

test("the contract migration refuses a link that stays in .hack, so a local credential stays out of tracked layers", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.json"),
    `${JSON.stringify({
      version: 1,
      vars: [{ key: "KEPT_SETTING", source: "plain_env", required: false }],
    })}\n`
  );
  await writeFile(
    resolve(repo.projectDir, ".env.local"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await symlink(".env.local", resolve(repo.projectDir, ".env"));
  const before = await hackDirEntries(repo);
  const error = await migrateLegacyRepo(repo, {}).catch(
    (caught: unknown) => caught
  );
  expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  expect((error as LegacyDotenvMigrationRefusalError).code).toBe(
    "E_PATH_CONFLICT"
  );
  expect((error as Error).message).toContain('".env" is a symlink');
  expect((error as Error).message).not.toContain(KEPT_VALUE);
  expect(await hackDirEntries(repo)).toEqual(before);
});

test("the contract migration refuses a dangling legacy link", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.json"),
    `${JSON.stringify({ version: 1, vars: [] })}\n`
  );
  await symlink("missing.env", resolve(repo.projectDir, ".env"));
  const error = await migrateLegacyRepo(repo, {}).catch(
    (caught: unknown) => caught
  );
  expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
});

test("the migration does not count a parent-directory env_file as a repeat", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, ../.env]\n"
  );
  await writeFile(resolve(repo.projectDir, ".env"), "A=1\n");
  await writeFile(resolve(repo.projectRoot, ".env"), "OTHER=2\n");
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
});

for (const section of ["secrets", "configs"]) {
  test(`the migration refuses top-level ${section} reading a key the default overlay changes`, async () => {
    const repo = await writeDefaultOverlayRepo({
      compose: `services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, .env.staging]\n${section}:\n  item:\n    environment: PORT\n`,
      base: "PORT=2\n",
      overlay: "PORT=3\n",
    });
    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: 'Compose reads "PORT"',
      hidden: [],
    });
  });
}

for (const [name, block] of [
  [
    "a bare build.args list entry",
    "    build:\n      context: .\n      args: [PORT]\n",
  ],
  [
    "a bare build.args map entry",
    "    build:\n      context: .\n      args:\n        PORT:\n",
  ],
] as const) {
  test(`the migration refuses ${name} the default overlay changes`, async () => {
    const repo = await writeDefaultOverlayRepo({
      compose: `services:\n  api:\n    image: alpine:3.20\n${block}    env_file: [.env, .env.staging]\n`,
      base: "PORT=2\n",
      overlay: "PORT=3\n",
    });
    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: 'Compose reads "PORT"',
      hidden: [],
    });
  });
}

test("the migration refuses a Compose setting the default overlay changes, even if the file never names it", async () => {
  const repo = await writeDefaultOverlayRepo({
    compose:
      "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, .env.staging]\n",
    base: "A=1\n",
    overlay: "A=1\nCOMPOSE_PROFILES=dev\n",
  });
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: 'Compose reads "COMPOSE_PROFILES"',
    hidden: [],
  });
});

test("the migration allows a default overlay key the Compose file never uses, including as part of a longer name", async () => {
  const repo = await writeDefaultOverlayRepo({
    compose:
      "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, .env.staging]\n    environment:\n      MY_PORT_X: fixed\n",
    base: "PORT=2\n",
    overlay: "PORT=3\n",
  });
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
});

for (const reference of ["Z=${PORT}", "Z=$PORT"]) {
  test(`the migration refuses another env_file with ${reference} when the default overlay changes that key`, async () => {
    const repo = await writeDefaultOverlayRepo({
      compose:
        "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, .env.staging, other.env]\n",
      base: "PORT=2\n",
      overlay: "PORT=3\n",
    });
    await writeFile(resolve(repo.projectDir, "other.env"), `${reference}\n`);
    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: 'Compose reads "PORT"',
      hidden: [],
    });
  });
}

test("the migration refuses a Compose file with several documents", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  api:\n    image: alpine:3.20\n    env_file: .env\n---\nservices:\n  api:\n    environment:\n      A: fixed\n"
  );
  await writeFile(resolve(repo.projectDir, ".env"), `A=${KEPT_VALUE}\n`);
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: "is not a single YAML document",
    hidden: [KEPT_VALUE],
  });
});

for (const key of [
  "DOCKER_HOST",
  "BUILDKIT_PROGRESS",
  "BUILDX_BUILDER",
  "HTTP_PROXY",
  "NO_PROXY",
  "SOURCE_DATE_EPOCH",
  "HOME",
  "PATH",
]) {
  test(`the migration refuses ${key} in a legacy file, changed or not`, async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `${key}=${KEPT_VALUE}\nA=1\n`
    );
    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: `the legacy .env files set "${key}"`,
      hidden: [KEPT_VALUE],
    });
  });
}

test("the migration allows a name that only starts like a tool setting", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    "HOME_PAGE=/x\nPATH_PREFIX=/y\nMY_DOCKER_HOST=z\n"
  );
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
});

test("the migration refuses a Compose file with include and no services", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "include:\n  - inc.yml\n"
  );
  await writeFile(resolve(repo.projectDir, ".env"), `A=${KEPT_VALUE}\n`);
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: "top-level include",
    hidden: [KEPT_VALUE],
  });
});

async function writeTeammateCheckout(): Promise<Repo> {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  return repo;
}

const LAYER_EMPTY =
  "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global: {}\n";

function unmigratedIn(repo: Repo) {
  return findUnmigratedLegacyDotenv({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    serviceNames: ["api"],
  });
}

test("a checkout with only its own .env migrates to its local layer after a teammate's migration landed", async () => {
  const repo = await writeTeammateCheckout();
  const tracked = await readFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    "utf8"
  );
  expect((await unmigratedIn(repo)).keys).toEqual(["KEPT_SETTING"]);

  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { KEPT_SETTING: KEPT_VALUE },
  });
  expect(
    await readFile(resolve(repo.projectDir, "hack.env.default.yaml"), "utf8")
  ).toBe(tracked);
  // Now delivered: nothing is unmigrated, and a second run refuses.
  expect((await unmigratedIn(repo)).keys).toEqual([]);
  await expectMigrationRefusal({
    repo,
    code: "E_PATH_CONFLICT",
    reason: "env layer files already exist",
    hidden: [KEPT_VALUE],
  });
});

test("an unrelated local layer doesn't hide a checkout's undelivered values, and migrating adds to its layer", async () => {
  const repo = await writeTeammateCheckout();
  await writeFile(
    resolve(repo.projectDir, "hack.env.x.local.yaml"),
    LAYER_EMPTY.replace("environment: default", "environment: x")
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.local.yaml"),
    `${LAYER_EMPTY.replace("global: {}", "global:\n    OTHER: kept")}`
  );
  expect((await unmigratedIn(repo)).keys).toEqual(["KEPT_SETTING"]);
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { OTHER: "kept", KEPT_SETTING: KEPT_VALUE },
  });
  expect((await unmigratedIn(repo)).keys).toEqual([]);
});

test("a stray state file doesn't hide undelivered values", async () => {
  const repo = await writeTeammateCheckout();
  await writeFile(resolve(repo.projectDir, ".env.state.json"), "{}\n");
  expect((await unmigratedIn(repo)).keys).toEqual(["KEPT_SETTING"]);
});

test("the migration refuses a key the local layer sets differently, and keeps both", async () => {
  const repo = await writeTeammateCheckout();
  const layer = LAYER_EMPTY.replace(
    "global: {}",
    "global:\n    KEPT_SETTING: other"
  );
  await writeFile(resolve(repo.projectDir, "hack.env.local.yaml"), layer);
  await expectMigrationRefusal({
    repo,
    code: "E_PATH_CONFLICT",
    reason: '"KEPT_SETTING" in hack.env.local.yaml',
    hidden: [KEPT_VALUE],
  });
  expect(
    await readFile(resolve(repo.projectDir, "hack.env.local.yaml"), "utf8")
  ).toBe(layer);
});

test("the migration doesn't copy a value the tracked layers already deliver", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY.replace("global: {}", "global:\n    SAME: team")
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `SAME=team\nMINE=${KEPT_VALUE}\n`
  );
  expect((await unmigratedIn(repo)).keys).toEqual(["MINE"]);
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { MINE: KEPT_VALUE },
  });
});

test("an overlay-only checkout is reported, and migrates", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    LAYER_EMPTY.replace("environment: default", "environment: staging")
  );
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `ONLY_HERE=${KEPT_VALUE}\n`
  );
  expect((await unmigratedIn(repo)).keys).toEqual(["ONLY_HERE"]);
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { ONLY_HERE: KEPT_VALUE },
  });
  expect((await unmigratedIn(repo)).keys).toEqual([]);
});

test("a contract project or a linked layer keeps the older behaviour", async () => {
  const contract = await writeTeammateCheckout();
  await writeFile(
    resolve(contract.projectDir, "hack.env.json"),
    `${JSON.stringify({ version: 1, vars: [] })}\n`
  );
  expect((await unmigratedIn(contract)).keys).toEqual([]);

  const linked = await writeTeammateCheckout();
  const target = resolve(linked.projectRoot, "elsewhere.yaml");
  await writeFile(
    target,
    LAYER_EMPTY.replace("environment: default", "environment: staging")
  );
  await symlink(target, resolve(linked.projectDir, "hack.env.staging.yaml"));
  await expectMigrationRefusal({
    repo: linked,
    code: "E_PATH_CONFLICT",
    reason: "Replace symlinked env layers with regular files",
    hidden: [KEPT_VALUE],
  });
});

test("materialize counts malformed names without revealing them", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    "first-fixture=x\nsecond-fixture=y\n"
  );
  const { message } = await inspectProjectEnvMaterialization({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    serviceNames: ["api"],
  });
  expect(message).toContain("2 malformed entries");
  expect(message).not.toContain("fixture");
});

test("diagnostics never echo a malformed entry, and it still blocks materialize", async () => {
  const secret = ["hunter", "2-synthetic"].join("");
  for (const line of [
    `sk-${secret}=x`,
    `postgres://u:${secret}@db/app?x=1`,
    `SECRET ${secret}=1`,
    `\u001b[31m${secret}=1`,
  ]) {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, "hack.env.default.yaml"),
      LAYER_EMPTY
    );
    await writeFile(resolve(repo.projectDir, ".env"), `${line}\n`);
    const unmigrated = await unmigratedIn(repo);
    expect(unmigrated.keys).toEqual([]);
    expect(unmigrated.malformedCount).toBe(1);
    const inspected = await inspectProjectEnvMaterialization({
      projectRoot: repo.projectRoot,
      projectDir: repo.projectDir,
      serviceNames: ["api"],
    });
    expect(inspected.message).toContain("1 malformed entry");
    expect(inspected.message).not.toContain(secret);
    const run = await runCli({
      repo,
      args: ["env", "materialize", "--path", repo.projectRoot],
    });
    expect(run.exitCode).not.toBe(0);
    expect(`${run.stdout}${run.stderr}`).not.toContain(secret);
    expect(await readFile(resolve(repo.projectDir, ".env"), "utf8")).toContain(
      secret
    );
  }
}, 120_000);

test("an unreadable legacy file is reported and goes to the migration, which refuses it", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  const envPath = resolve(repo.projectDir, ".env");
  await writeFile(envPath, `KEPT_SETTING=${KEPT_VALUE}\n`);
  await chmod(envPath, 0o000);
  try {
    expect((await unmigratedIn(repo)).unreadableFiles).toEqual([".env"]);
    const inspected = await inspectProjectEnvMaterialization({
      projectRoot: repo.projectRoot,
      projectDir: repo.projectDir,
      serviceNames: ["api"],
    });
    expect(inspected.message).toContain("can't read .env");
    expect(inspected.message).toContain("hack doctor --migrate-env-config");
    const error = await migrateLegacyRepo(repo, {
      migrateUndeclaredDotenv: true,
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
    expect((error as LegacyDotenvMigrationRefusalError).code).toBe(
      "E_PERMISSION"
    );
  } finally {
    await chmod(envPath, 0o600);
  }
});

test("hack env materialize refuses to replace a checkout's only copy, and keeps the file", async () => {
  const repo = await writeTeammateCheckout();
  const envPath = resolve(repo.projectDir, ".env");
  const run = await runCli({
    repo,
    args: ["env", "materialize", "--path", repo.projectRoot],
  });
  expect(run.exitCode).not.toBe(0);
  const output = `${run.stdout}${run.stderr}`;
  expect(output).toContain("E_CONFIG_INVALID");
  expect(output).toContain("KEPT_SETTING");
  expect(output).not.toContain(KEPT_VALUE);
  expect(await readFile(envPath, "utf8")).toContain(KEPT_VALUE);

  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  const after = await runCli({
    repo,
    args: ["env", "materialize", "--path", repo.projectRoot],
  });
  expect(after.exitCode).toBe(0);
  expect(await readFile(envPath, "utf8")).toContain(KEPT_VALUE);
}, 60_000);

test("doctor names a checkout's unmigrated keys, not their values", async () => {
  const repo = await writeTeammateCheckout();
  const inspected = await inspectProjectEnvMaterialization({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    serviceNames: ["api"],
  });
  expect(inspected.message).toContain("KEPT_SETTING");
  expect(inspected.message).toContain("hack doctor --migrate-env-config");
  expect(inspected.message).not.toContain(KEPT_VALUE);
});

for (const [name, layer] of [
  ["invalid YAML", "version: ["],
  [
    "a newer version",
    "version: 2\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    KEEP: x\n",
  ],
] as const) {
  test(`the migration leaves a local layer with ${name} alone and refuses`, async () => {
    const repo = await writeTeammateCheckout();
    const path = resolve(repo.projectDir, "hack.env.local.yaml");
    await writeFile(path, layer);
    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: "hack.env.local.yaml can't be read as an env layer",
      hidden: [KEPT_VALUE],
    });
    expect(await readFile(path, "utf8")).toBe(layer);
  });
}

test("the migration refuses a local overlay that disagrees with its legacy overlay, even when that entry equals the base", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  const local = LAYER_EMPTY.replace(
    "environment: default",
    "environment: staging"
  ).replace("global: {}", "global:\n    A: stage");
  const path = resolve(repo.projectDir, "hack.env.staging.local.yaml");
  await writeFile(path, local);
  await writeFile(resolve(repo.projectDir, ".env"), `A=${KEPT_VALUE}\n`);
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `A=${KEPT_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_PATH_CONFLICT",
    reason: '"A" in hack.env.staging.local.yaml',
    hidden: [KEPT_VALUE],
  });
  expect(await readFile(path, "utf8")).toBe(local);
});

test("adding migrated values to a readable local layer makes it private, and keeps its other entries", async () => {
  const repo = await writeTeammateCheckout();
  const path = resolve(repo.projectDir, "hack.env.local.yaml");
  await writeFile(
    path,
    LAYER_EMPTY.replace(
      "global: {}",
      "global:\n    OTHER: kept\n  api:\n    SCOPED: yes"
    )
  );
  await chmod(path, 0o644);
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect((await lstat(path)).mode & 0o777).toBe(0o600);
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { OTHER: "kept", KEPT_SETTING: KEPT_VALUE },
    api: { SCOPED: "yes" },
  });
});

test("the migration refuses an unreadable local layer, so no value is lost and .env survives", async () => {
  const repo = await writeTeammateCheckout();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(resolve(repo.projectDir, ".env.staging"), "OVERLAY_ONLY=2\n");
  const path = resolve(repo.projectDir, "hack.env.local.yaml");
  await writeFile(path, LAYER_EMPTY);
  await chmod(path, 0o000);
  try {
    const error = await migrateLegacyRepo(repo, {
      migrateUndeclaredDotenv: true,
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
    expect((error as Error).message).toContain(
      "hack.env.local.yaml can't be read as an env layer"
    );
    expect(await readFile(resolve(repo.projectDir, ".env"), "utf8")).toContain(
      KEPT_VALUE
    );
    expect(
      await lstat(
        resolve(repo.projectDir, "hack.env.staging.local.yaml")
      ).catch(() => null)
    ).toBeNull();
  } finally {
    await chmod(path, 0o600);
  }
});

test("the migration refuses an unreadable local overlay that its legacy overlay could disagree with", async () => {
  const repo = await writeTeammateCheckout();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const path = resolve(repo.projectDir, "hack.env.staging.local.yaml");
  await writeFile(path, "version: [");
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: "hack.env.staging.local.yaml can't be read as an env layer",
    hidden: [KEPT_VALUE],
  });
  expect(await readFile(path, "utf8")).toBe("version: [");
});

async function localLayerFixture(): Promise<{
  readonly repo: Repo;
  readonly path: string;
  readonly config: {
    readonly version: 1;
    readonly environment: string;
    readonly secretsprovider: "project_key";
    readonly values: { readonly global: { readonly NEW_KEY: string } };
  };
}> {
  const repo = await createLegacyRepo();
  const path = resolve(repo.projectDir, "hack.env.local.yaml");
  await writeFile(path, LAYER_EMPTY);
  return {
    repo,
    path,
    config: {
      version: 1,
      environment: "default",
      secretsprovider: "project_key",
      values: { global: { NEW_KEY: KEPT_VALUE } },
    },
  };
}

async function stagingFiles(repo: Repo): Promise<readonly string[]> {
  return (await readdir(repo.projectDir)).filter((name) =>
    name.endsWith(".tmp")
  );
}

test("a local layer that changed before the first read is refused and left alone", async () => {
  const { repo, path, config } = await localLayerFixture();
  await writeFile(path, `${LAYER_EMPTY}# changed\n`);
  const error = await replaceLocalLayerPrivately({
    projectDir: repo.projectDir,
    path,
    config,
    expectedExisting: LAYER_EMPTY,
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  expect((error as Error).message).toContain("changed during the migration");
  expect(await readFile(path, "utf8")).toBe(`${LAYER_EMPTY}# changed\n`);
});

test("a local layer that changed after staging is refused at the last check, with nothing lost or left behind", async () => {
  const { repo, path, config } = await localLayerFixture();
  const changed = `${LAYER_EMPTY}# changed after the first read\n`;
  const error = await replaceLocalLayerPrivately({
    projectDir: repo.projectDir,
    path,
    config,
    expectedExisting: LAYER_EMPTY,
    beforeFinalCheck: () => writeFile(path, changed),
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  expect((error as Error).message).toContain("changed during the migration");
  expect(await readFile(path, "utf8")).toBe(changed);
  expect(await stagingFiles(repo)).toEqual([]);
});

test("a link planted at the local layer path after staging is refused, and its target is untouched", async () => {
  const { repo, path, config } = await localLayerFixture();
  const outside = resolve(repo.root, "outside.yaml");
  await writeFile(outside, LAYER_EMPTY);
  await chmod(outside, 0o644);
  const error = await replaceLocalLayerPrivately({
    projectDir: repo.projectDir,
    path,
    config,
    expectedExisting: LAYER_EMPTY,
    beforeFinalCheck: async () => {
      await rm(path);
      await symlink(outside, path);
    },
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  expect(await readFile(outside, "utf8")).toBe(LAYER_EMPTY);
  expect((await lstat(outside)).mode & 0o777).toBe(0o644);
  expect(await stagingFiles(repo)).toEqual([]);
});

test("an unchanged local layer is replaced privately, with the new content", async () => {
  const { repo, path, config } = await localLayerFixture();
  await chmod(path, 0o644);
  await replaceLocalLayerPrivately({
    projectDir: repo.projectDir,
    path,
    config,
    expectedExisting: LAYER_EMPTY,
  });
  expect((await lstat(path)).mode & 0o777).toBe(0o600);
  expect(await readFile(path, "utf8")).toContain("NEW_KEY");
  expect(await stagingFiles(repo)).toEqual([]);
});

async function stagingValue(repo: Repo): Promise<string | undefined> {
  const resolved = await resolveProjectEnvConfig({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    envName: "staging",
    serviceNames: ["api"],
  });
  return resolved?.globalEnv.PORT;
}

const TRACKED_STAGING = LAYER_EMPTY.replace(
  "environment: default",
  "environment: staging"
).replace("global: {}", "global:\n    PORT: stage");

test("the migration keeps an overlay value the tracked overlay delivers today, when the new local base would outrank it", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    TRACKED_STAGING
  );
  await writeFile(resolve(repo.projectDir, ".env"), "PORT=legacy\n");
  await writeFile(resolve(repo.projectDir, ".env.staging"), "PORT=stage\n");
  expect(await stagingValue(repo)).toBe("stage");

  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(await stagingValue(repo)).toBe("stage");
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { PORT: "legacy" },
  });
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { PORT: "stage" },
  });
  expect((await unmigratedIn(repo)).keys).toEqual([]);
});

test("the migration accepts a local overlay already holding the value the overlay file sets", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.local.yaml"),
    TRACKED_STAGING
  );
  await writeFile(resolve(repo.projectDir, ".env"), "PORT=legacy\n");
  await writeFile(resolve(repo.projectDir, ".env.staging"), "PORT=stage\n");

  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(await stagingValue(repo)).toBe("stage");
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { PORT: "legacy" },
  });
  expect((await unmigratedIn(repo)).keys).toEqual([]);
});

test("the migration refuses a base value that would replace a tracked overlay's value its legacy overlay doesn't set", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    TRACKED_STAGING
  );
  await writeFile(resolve(repo.projectDir, ".env"), `PORT=${KEPT_VALUE}\n`);
  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '.hack/.env sets "PORT" for "staging"',
    hidden: [KEPT_VALUE],
  });
  expect(await stagingValue(repo)).toBe("stage");
});

test("an overlay entry equal to a base the tracked default delivers is migrated, so the key doesn't stay reported", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY.replace("global: {}", "global:\n    PORT: legacy")
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    TRACKED_STAGING
  );
  await writeFile(resolve(repo.projectDir, ".env"), "PORT=legacy\n");
  await writeFile(resolve(repo.projectDir, ".env.staging"), "PORT=legacy\n");
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect(await stagingValue(repo)).toBe("legacy");
  expect((await unmigratedIn(repo)).keys).toEqual([]);
});

test("an overlay entry equal to the base is kept when a tracked overlay overrides it, alongside a new base key", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY.replace("global: {}", "global:\n    PORT: legacy")
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    TRACKED_STAGING
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `PORT=legacy\nNEW_KEY=${KEPT_VALUE}\n`
  );
  await writeFile(resolve(repo.projectDir, ".env.staging"), "PORT=legacy\n");
  expect(await stagingValue(repo)).toBe("stage");

  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(await stagingValue(repo)).toBe("legacy");
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { NEW_KEY: KEPT_VALUE },
  });
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { PORT: "legacy" },
  });
  expect((await unmigratedIn(repo)).keys).toEqual([]);
});

test("the migration doesn't refuse a base value over an empty tracked overlay", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY.replace("global: {}", "global:\n    PORT: team")
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    LAYER_EMPTY.replace("environment: default", "environment: staging")
  );
  await writeFile(resolve(repo.projectDir, ".env"), "PORT=mine\n");
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { PORT: "mine" },
  });
});

test("the refusal warns that a value Compose interpolates can't be set per service, and names --env for an overlay", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    'services:\n  web:\n    image: alpine:3.20\n    ports:\n      - "${SYNTH_PORT}:3000"\n'
  );
  await writeFile(resolve(repo.projectDir, ".env"), "SYNTH_PORT=8080\n");
  const error = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  const { message } = error as Error;
  expect(message).toContain(
    "A value Compose interpolates can't be set per service"
  );
  expect(message).toContain("keep it in your shell");
  expect(message).toContain("--env <name>");
  expect(message).not.toContain("8080");
});

test("an unlisted non-default overlay identical to the base migrates without an overlay layer", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect(
    await lstat(resolve(repo.projectDir, "hack.env.staging.local.yaml")).catch(
      () => null
    )
  ).toBeNull();
});

test("a git-tracked legacy file isn't offered for cleanup when nothing in Compose holds it back", async () => {
  const repo = await createLegacyRepo();
  await git({ repo, args: ["init", "-q"] });
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services: {}\n"
  );
  const tracked = resolve(repo.projectDir, ".env");
  await writeFile(tracked, `KEPT_SETTING=${KEPT_VALUE}\n`);
  await git({ repo, args: ["add", "-f", ".hack/.env"] });
  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });
  expect(migrated.legacyDetected).toBe(true);
  expect(migrated.cleanupCandidates).not.toContain(tracked);
  expect(await readFile(tracked, "utf8")).toContain(KEPT_VALUE);
});

test("the migration doesn't treat generated .env output as legacy base values", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY.replace("global: {}", "global:\n    PORT: team")
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    TRACKED_STAGING
  );
  const serviceNames = ["api"];
  await materializeProjectEnv({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    envName: "staging",
    serviceNames,
  });
  expect(await readFile(resolve(repo.projectDir, ".env"), "utf8")).toContain(
    "PORT=stage"
  );
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `ONLY_HERE=${KEPT_VALUE}\n`
  );
  const baseValue = async () =>
    (
      await resolveProjectEnvConfig({
        projectRoot: repo.projectRoot,
        projectDir: repo.projectDir,
        envName: null,
        serviceNames,
      })
    )?.globalEnv.PORT;
  expect(await baseValue()).toBe("team");
  expect((await unmigratedIn(repo)).keys).toEqual(["ONLY_HERE"]);

  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(await baseValue()).toBe("team");
  expect(await stagingValue(repo)).toBe("stage");
  expect(
    await lstat(resolve(repo.projectDir, "hack.env.local.yaml")).catch(
      () => null
    )
  ).toBeNull();
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { ONLY_HERE: KEPT_VALUE },
  });
  expect((await unmigratedIn(repo)).keys).toEqual([]);
});

/** A checkout whose `.env` was generated from tracked layers, with a new overlay key to migrate. */
async function writeGeneratedCheckout(opts: {
  readonly envName: string | null;
  readonly serviceName?: string;
  readonly defaultLayerValues?: string;
}): Promise<Repo> {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY.replace(
      "  global: {}\n",
      opts.defaultLayerValues ?? "  global:\n    PORT: team\n"
    )
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    TRACKED_STAGING
  );
  await materializeProjectEnv({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    envName: opts.envName,
    serviceName: opts.serviceName,
    serviceNames: ["api"],
  });
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `ONLY_HERE=${KEPT_VALUE}\n`
  );
  return repo;
}

const GENERATED_MISMATCH = "isn't what `hack env materialize` would write";

test("a state file left from another branch doesn't make a real .env generated output", async () => {
  const repo = await createLegacyRepo();
  const defaultLayer = resolve(repo.projectDir, "hack.env.default.yaml");
  await writeFile(defaultLayer, LAYER_EMPTY);
  await materializeProjectEnv({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    envName: null,
    serviceNames: ["api"],
  });
  // Both files are gitignored, so switching to a branch without layers leaves them.
  await rm(defaultLayer);
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );

  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { KEPT_SETTING: KEPT_VALUE },
  });
});

test("the migration refuses a generated .env with a value added by hand, and keeps it", async () => {
  const repo = await writeGeneratedCheckout({ envName: "staging" });
  await appendFile(
    resolve(repo.projectDir, ".env"),
    `EXTRA=${BASE_ONLY_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_PATH_CONFLICT",
    reason: GENERATED_MISMATCH,
    hidden: [BASE_ONLY_VALUE, KEPT_VALUE],
  });
});

test("after that refusal, deleting the state file migrates .env as the legacy file it now is", async () => {
  const repo = await writeGeneratedCheckout({ envName: null });
  await appendFile(
    resolve(repo.projectDir, ".env"),
    `EXTRA=${BASE_ONLY_VALUE}\n`
  );
  await expectMigrationRefusal({
    repo,
    code: "E_PATH_CONFLICT",
    reason: GENERATED_MISMATCH,
    hidden: [BASE_ONLY_VALUE, KEPT_VALUE],
  });

  await rm(resolve(repo.projectDir, ".env.state.json"));
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { EXTRA: BASE_ONLY_VALUE },
  });
});

test("the migration refuses a generated .env its layers have moved past, until materialize runs again", async () => {
  const repo = await writeGeneratedCheckout({ envName: "staging" });
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    TRACKED_STAGING.replace("PORT: stage", "PORT: moved")
  );
  await expectMigrationRefusal({
    repo,
    code: "E_PATH_CONFLICT",
    reason: GENERATED_MISMATCH,
    hidden: [KEPT_VALUE],
  });

  await materializeProjectEnv({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    envName: "staging",
    serviceNames: ["api"],
  });
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(
    await lstat(resolve(repo.projectDir, "hack.env.local.yaml")).catch(
      () => null
    )
  ).toBeNull();
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { ONLY_HERE: KEPT_VALUE },
  });
});

test("a generated .env is not offered for cleanup, because the migration didn't read it", async () => {
  const repo = await writeGeneratedCheckout({ envName: "staging" });
  const envPath = resolve(repo.projectDir, ".env");
  const before = await readFile(envPath, "utf8");

  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });

  expect(migrated.cleanupCandidates).not.toContain(envPath);
  expect(migrated.blockedCleanupCandidates).not.toContain(envPath);
  expect(await readFile(envPath, "utf8")).toBe(before);
});

test("a .env generated for one service matches using the scope its state file records", async () => {
  const repo = await writeGeneratedCheckout({
    envName: null,
    serviceName: "api",
    defaultLayerValues:
      "  global:\n    PORT: team\n  api:\n    SCOPED: only-api\n",
  });
  expect(await readFile(resolve(repo.projectDir, ".env"), "utf8")).toContain(
    "SCOPED=only-api"
  );

  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(
    await lstat(resolve(repo.projectDir, "hack.env.local.yaml")).catch(
      () => null
    )
  ).toBeNull();
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { ONLY_HERE: KEPT_VALUE },
  });
});

test("after a real branch switch, a stale state file doesn't cost a real .env its values", async () => {
  const repo = await createLegacyRepo();
  await git({ repo, args: ["init", "--quiet", "--initial-branch=main"] });
  await git({ repo, args: ["add", "-A"] });
  await git({ repo, args: ["commit", "--quiet", "-m", "legacy"] });

  await git({ repo, args: ["checkout", "--quiet", "-b", "layers"] });
  const defaultLayer = resolve(repo.projectDir, "hack.env.default.yaml");
  await writeFile(defaultLayer, LAYER_EMPTY);
  await git({ repo, args: ["add", "-A"] });
  await git({ repo, args: ["commit", "--quiet", "-m", "layers"] });
  await materializeProjectEnv({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    envName: null,
    serviceNames: ["api"],
  });

  await git({ repo, args: ["checkout", "--quiet", "main"] });
  expect(await lstat(defaultLayer).catch(() => null)).toBeNull();
  const statePath = resolve(repo.projectDir, ".env.state.json");
  expect(await lstat(statePath).catch(() => null)).not.toBeNull();
  const envPath = resolve(repo.projectDir, ".env");
  await appendFile(envPath, `KEPT_SETTING=${KEPT_VALUE}\n`);

  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });

  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { KEPT_SETTING: KEPT_VALUE },
  });
  expect(await readFile(envPath, "utf8")).toContain(KEPT_VALUE);
  // Offered only now that the layer holds what the file held.
  expect([
    ...migrated.cleanupCandidates,
    ...migrated.blockedCleanupCandidates,
  ]).toContain(envPath);
});

test("the refusal's materialize recovery runs with an overlay key waiting, and keeps every value", async () => {
  const repo = await writeGeneratedCheckout({ envName: "staging" });
  const envPath = resolve(repo.projectDir, ".env");
  await appendFile(envPath, `EXTRA=${BASE_ONLY_VALUE}\n`);
  await expectMigrationRefusal({
    repo,
    code: "E_PATH_CONFLICT",
    reason: GENERATED_MISMATCH,
    hidden: [BASE_ONLY_VALUE, KEPT_VALUE],
  });

  const moved = await runCli({
    repo,
    args: [
      "env",
      "set",
      "EXTRA",
      "--local",
      "--value-stdin",
      "--path",
      repo.projectRoot,
    ],
    stdin: `${BASE_ONLY_VALUE}\n`,
  });
  expect(moved.exitCode).toBe(0);
  const materialized = await runCli({
    repo,
    args: [
      "env",
      "materialize",
      "--env",
      "staging",
      "--path",
      repo.projectRoot,
    ],
  });
  expect(materialized.exitCode).toBe(0);
  // Materialize writes only .env, so the overlay's value is still there to migrate.
  expect(
    await readFile(resolve(repo.projectDir, ".env.staging"), "utf8")
  ).toContain(KEPT_VALUE);
  expect((await unmigratedIn(repo)).keys).toEqual(["ONLY_HERE"]);

  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { EXTRA: BASE_ONLY_VALUE },
  });
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { ONLY_HERE: KEPT_VALUE },
  });
  expect((await unmigratedIn(repo)).keys).toEqual([]);
}, 60_000);

test("materialize still refuses a real .env with no state file when an overlay key is waiting too", async () => {
  const repo = await writeTeammateCheckout();
  const envPath = resolve(repo.projectDir, ".env");
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `ONLY_HERE=${NEW_VALUE}\n`
  );
  const run = await runCli({
    repo,
    args: ["env", "materialize", "--path", repo.projectRoot],
  });
  expect(run.exitCode).not.toBe(0);
  const output = `${run.stdout}${run.stderr}`;
  expect(output).toContain("KEPT_SETTING");
  expect(output).not.toContain(KEPT_VALUE);
  expect(await readFile(envPath, "utf8")).toContain(KEPT_VALUE);
}, 60_000);

test("the migration refuses a .env whose state file can't be parsed, while layers exist", async () => {
  const repo = await writeGeneratedCheckout({ envName: "staging" });
  await writeFile(resolve(repo.projectDir, ".env.state.json"), "{not json\n");
  await expectMigrationRefusal({
    repo,
    code: "E_PATH_CONFLICT",
    reason: "state file can't be read",
    hidden: [KEPT_VALUE],
  });
});

test("without layers, an unparseable state file doesn't stop a real .env migrating", async () => {
  const repo = await createLegacyRepo();
  await writeFile(resolve(repo.projectDir, ".env.state.json"), "{not json\n");
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );

  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { KEPT_SETTING: KEPT_VALUE },
  });
});

/** For a state entry `legacySnapshot` can't read: refuses, and `.env` and the entries stay. */
async function expectUnreadableStateRefused(repo: Repo): Promise<void> {
  const envPath = resolve(repo.projectDir, ".env");
  const envBefore = await readFile(envPath, "utf8");
  const entriesBefore = await hackDirEntries(repo);
  const error = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  const refusal = error as LegacyDotenvMigrationRefusalError;
  expect(refusal.code).toBe("E_PATH_CONFLICT");
  expect(refusal.message).toContain("state file can't be read");
  expect(refusal.message).not.toContain(KEPT_VALUE);
  expect(await readFile(envPath, "utf8")).toBe(envBefore);
  expect(await hackDirEntries(repo)).toEqual(entriesBefore);
}

test("a dangling state link isn't absent: the migration refuses, and generated values aren't pinned", async () => {
  const repo = await writeGeneratedCheckout({ envName: "staging" });
  const statePath = resolve(repo.projectDir, ".env.state.json");
  await rm(statePath);
  await symlink(resolve(repo.root, "state-file-that-is-gone"), statePath);
  await expectUnreadableStateRefused(repo);
  expect(await readlink(statePath)).toBe(
    resolve(repo.root, "state-file-that-is-gone")
  );
});

test.skipIf(RUNS_AS_ROOT)(
  "a state entry that can't be read refuses the same way",
  async () => {
    const repo = await writeGeneratedCheckout({ envName: "staging" });
    const statePath = resolve(repo.projectDir, ".env.state.json");
    await chmod(statePath, 0o000);
    try {
      await expectUnreadableStateRefused(repo);
    } finally {
      await chmod(statePath, 0o600);
    }
  }
);

test("a directory at the state path refuses the same way", async () => {
  const repo = await writeGeneratedCheckout({ envName: "staging" });
  const statePath = resolve(repo.projectDir, ".env.state.json");
  await rm(statePath);
  await mkdir(statePath);
  await expectUnreadableStateRefused(repo);
});

test("without layers, a dangling state link doesn't stop a real .env migrating", async () => {
  const repo = await createLegacyRepo();
  await symlink(
    resolve(repo.root, "state-file-that-is-gone"),
    resolve(repo.projectDir, ".env.state.json")
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );

  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { KEPT_SETTING: KEPT_VALUE },
  });
});

test("following the printed recovery through doctor keeps the overlay's and the manual values", async () => {
  const repo = await writeGeneratedCheckout({ envName: "staging" });
  const envPath = resolve(repo.projectDir, ".env");
  const stagingPath = resolve(repo.projectDir, ".env.staging");
  const stagingBytes = await readFile(stagingPath);
  const manualLine = `EXTRA=${BASE_ONLY_VALUE}\n`;
  await appendFile(envPath, manualLine);
  const editedBytes = await readFile(envPath, "utf8");
  const doctor = () =>
    runCli({
      repo,
      args: ["doctor", "--migrate-env-config", "--path", repo.projectRoot],
    });

  const refused = await doctor();
  const refusedOutput = `${refused.stdout}${refused.stderr}`;
  expect(refusedOutput).toContain("hack env materialize");
  expect(refusedOutput).toContain("hack env set --local");
  expect(refusedOutput).not.toContain(BASE_ONLY_VALUE);
  expect(refusedOutput).not.toContain(KEPT_VALUE);
  expect(await readFile(envPath, "utf8")).toBe(editedBytes);
  expect((await readFile(stagingPath)).equals(stagingBytes)).toBe(true);

  const moved = await runCli({
    repo,
    args: [
      "env",
      "set",
      "EXTRA",
      "--local",
      "--value-stdin",
      "--path",
      repo.projectRoot,
    ],
    stdin: `${BASE_ONLY_VALUE}\n`,
  });
  expect(moved.exitCode).toBe(0);
  const materialized = await runCli({
    repo,
    args: [
      "env",
      "materialize",
      "--env",
      "staging",
      "--path",
      repo.projectRoot,
    ],
  });
  expect(materialized.exitCode).toBe(0);
  expect(await readFile(envPath, "utf8")).toContain(manualLine);
  expect((await readFile(stagingPath)).equals(stagingBytes)).toBe(true);

  const recovered = await doctor();
  const recoveredOutput = `${recovered.stdout}${recovered.stderr}`;
  expect(recoveredOutput).not.toContain(BASE_ONLY_VALUE);
  expect(recoveredOutput).not.toContain(KEPT_VALUE);
  // Doctor's exit code also reflects Docker, so assert on what it migrated.
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { EXTRA: BASE_ONLY_VALUE },
  });
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { ONLY_HERE: KEPT_VALUE },
  });
  expect(await readFile(envPath, "utf8")).toContain(manualLine);
}, 60_000);

test("with a corrupt state and a .env generated for staging, deleting both files breaks the loop", async () => {
  const repo = await writeGeneratedCheckout({ envName: "staging" });
  const envPath = resolve(repo.projectDir, ".env");
  const statePath = resolve(repo.projectDir, ".env.state.json");
  await writeFile(statePath, "{not json\n");
  const materialize = () =>
    runCli({
      repo,
      args: ["env", "materialize", "--path", repo.projectRoot],
    });
  await expectMigrationRefusal({
    repo,
    code: "E_PATH_CONFLICT",
    reason: "state file can't be read",
    hidden: [KEPT_VALUE],
  });
  expect((await materialize()).exitCode).not.toBe(0);

  await rm(envPath);
  await rm(statePath);
  expect((await materialize()).exitCode).toBe(0);
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });

  expect(
    await lstat(resolve(repo.projectDir, "hack.env.local.yaml")).catch(
      () => null
    )
  ).toBeNull();
  expect(await readLayerValues(repo, "hack.env.staging.local.yaml")).toEqual({
    global: { ONLY_HERE: KEPT_VALUE },
  });
}, 60_000);

const TWO_ENV_FILES =
  "services:\n  api:\n    image: alpine:3.20\n    env_file: [.env, other.env]\n";

/** Every entry's bytes, null for one that can't be read. */
async function hackDirContents(
  repo: Repo
): Promise<Record<string, string | null>> {
  const contents: Record<string, string | null> = {};
  for (const name of await hackDirEntries(repo)) {
    contents[name] = await readFile(
      resolve(repo.projectDir, name),
      "base64"
    ).catch(() => null);
  }
  return contents;
}

/** Refuses with `code`, and writes no layer and changes nothing already there. */
async function expectMigrationRefused(
  repo: Repo,
  code: string,
  reason: string
): Promise<void> {
  const contentsBefore = await hackDirContents(repo);
  const error = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  const refusal = error as LegacyDotenvMigrationRefusalError;
  expect(refusal.code).toBe(code as typeof refusal.code);
  expect(refusal.message).toContain(reason);
  expect(refusal.message).not.toContain(KEPT_VALUE);
  expect(await hackDirContents(repo)).toEqual(contentsBefore);
}

const LAYER_UNREADABLE = "an env layer can't be read or resolved";

test("an unparseable tracked overlay layer refuses instead of pinning the base over it", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    "<<<<<<< HEAD\nvalues: [\n"
  );
  await expectMigrationRefused(
    repo,
    "E_CONFIG_INVALID",
    "Run `hack env list --env staging` to see the error"
  );
  // The command the refusal names shows the problem, which a plain list doesn't.
  const named = await runCli({
    repo,
    args: ["env", "list", "--env", "staging", "--path", repo.projectRoot],
  });
  expect(named.exitCode).not.toBe(0);
  expect(`${named.stdout}\n${named.stderr}`).toContain("hack.env.staging.yaml");
});

test("an overlay layer whose project env key is missing refuses and names that overlay", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    LAYER_EMPTY.replace(
      "  global: {}\n",
      "  global:\n    STAGING_SECRET:\n      secure: v1:synthetic-ciphertext-not-valid-for-decryption\n"
    )
  );
  const inherited = process.env.HACK_ENV_SECRET_KEY;
  Reflect.deleteProperty(process.env, "HACK_ENV_SECRET_KEY");
  try {
    await expectMigrationRefused(
      repo,
      "E_CONFIG_INVALID",
      "Run `hack env list --env staging` to see the error"
    );
  } finally {
    if (inherited !== undefined) {
      process.env.HACK_ENV_SECRET_KEY = inherited;
    }
  }
});

for (const [fileName, shown] of [
  ["hack.env.$(touch x).yaml", '"hack.env.$(touch x).yaml"'],
  ["hack.env.My_Overlay.yaml", '"hack.env.My_Overlay.yaml"'],
  ["hack.env.base.yaml", '"hack.env.base.yaml"'],
] as const) {
  test(`the layer refusal names ${fileName} instead of building a command from it`, async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    await writeFile(
      resolve(repo.projectDir, "hack.env.default.yaml"),
      LAYER_EMPTY
    );
    await writeFile(
      resolve(repo.projectDir, fileName),
      "<<<<<<< HEAD\nvalues: [\n"
    );
    const error = await migrateLegacyRepo(repo, {
      migrateUndeclaredDotenv: true,
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
    expect((error as Error).message).toContain(`Check ${shown}`);
    expect((error as Error).message).not.toContain("hack env list");
  });
}

test("an unparseable default layer refuses instead of pinning every value locally", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    "<<<<<<< HEAD\nvalues: [\n"
  );
  await expectMigrationRefused(repo, "E_CONFIG_INVALID", LAYER_UNREADABLE);
});

test.skipIf(RUNS_AS_ROOT)(
  "a default layer that can't be read refuses the same way",
  async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    const layer = resolve(repo.projectDir, "hack.env.default.yaml");
    await writeFile(layer, LAYER_EMPTY);
    await chmod(layer, 0o000);
    try {
      await expectMigrationRefused(repo, "E_CONFIG_INVALID", LAYER_UNREADABLE);
    } finally {
      await chmod(layer, 0o600);
    }
  }
);

for (const [form, line] of [
  ["export", "export KEPT_SETTING=other"],
  ["colon", "KEPT_SETTING: other"],
  ["bare", "KEPT_SETTING"],
  ["after a closing quote", "A='x' KEPT_SETTING=other"],
  ["right after a closing quote", "A='x'KEPT_SETTING=other"],
  ["CRLF", "export KEPT_SETTING=other\r"],
  ["indented", "  KEPT_SETTING=other"],
  ["BOM", "\uFEFFKEPT_SETTING=other"],
] as const) {
  test(`another env_file that sets a migrated key in ${form} form refuses`, async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
      TWO_ENV_FILES
    );
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    await writeFile(resolve(repo.projectDir, "other.env"), `${line}\n`);
    await expectMigrationRefused(
      repo,
      "E_CONFIG_INVALID",
      '"KEPT_SETTING" ("other.env" in "api")'
    );
  });
}

test("another env_file that only mentions a migrated key in a comment or a value still migrates", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    TWO_ENV_FILES
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  await writeFile(
    resolve(repo.projectDir, "other.env"),
    "# KEPT_SETTING is set elsewhere\n# KEPT_SETTING=old\nOTHER=KEPT_SETTING\nFOO=bar # used by KEPT_SETTING\n"
  );
  await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
  expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
    global: { KEPT_SETTING: KEPT_VALUE },
  });
});

test.skipIf(RUNS_AS_ROOT)(
  "a Compose file that can't be read refuses instead of skipping the Compose checks",
  async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    const composeFile = resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME);
    await chmod(composeFile, 0o000);
    try {
      await expectMigrationRefused(
        repo,
        "E_PERMISSION",
        "exists but cannot be read"
      );
    } finally {
      await chmod(composeFile, 0o644);
    }
  }
);

test.skipIf(RUNS_AS_ROOT)(
  "a Compose file that can't be read refuses with nothing to migrate too",
  async () => {
    const repo = await createLegacyRepo();
    const composeFile = resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME);
    await chmod(composeFile, 0o000);
    try {
      await expectMigrationRefused(
        repo,
        "E_PERMISSION",
        "exists but cannot be read"
      );
    } finally {
      await chmod(composeFile, 0o644);
    }
  }
);

test("a dangling Compose link refuses the same way", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const composeFile = resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME);
  await rm(composeFile);
  await symlink(resolve(repo.root, "compose-that-is-gone"), composeFile);
  await expectMigrationRefused(
    repo,
    "E_PERMISSION",
    "exists but cannot be read"
  );
});

test.skipIf(RUNS_AS_ROOT)(
  "a state link into a directory without search permission refuses, and generated values aren't pinned",
  async () => {
    const repo = await writeGeneratedCheckout({ envName: "staging" });
    const locked = resolve(repo.root, "locked");
    await mkdir(locked);
    const statePath = resolve(repo.projectDir, ".env.state.json");
    const target = resolve(locked, "state.json");
    await writeFile(target, await readFile(statePath));
    await rm(statePath);
    await symlink(target, statePath);
    await chmod(locked, 0o600);
    try {
      await expectUnreadableStateRefused(repo);
    } finally {
      await chmod(locked, 0o700);
    }
  }
);

test.skipIf(RUNS_AS_ROOT)(
  "without layers, a state link into a directory without search permission doesn't stop a real .env migrating",
  async () => {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    const locked = resolve(repo.root, "locked");
    await mkdir(locked);
    await symlink(
      resolve(locked, "state.json"),
      resolve(repo.projectDir, ".env.state.json")
    );
    await chmod(locked, 0o600);
    try {
      await migrateLegacyRepo(repo, { migrateUndeclaredDotenv: true });
    } finally {
      await chmod(locked, 0o700);
    }
    expect(await readLayerValues(repo, "hack.env.local.yaml")).toEqual({
      global: { KEPT_SETTING: KEPT_VALUE },
    });
  }
);

const LEAVES_PROJECT = "its path must resolve inside the project";

test("a layer linked outside the project refuses the migration", async () => {
  for (const kind of ["file", "directory"] as const) {
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );
    const target = resolve(repo.root, "outside-target");
    if (kind === "file") {
      await writeFile(target, LAYER);
    } else {
      await mkdir(target);
    }
    await symlink(target, resolve(repo.projectDir, "hack.env.staging.yaml"));
    const before = await hackDirContents(repo);

    const error = await migrateLegacyRepo(repo, {
      migrateUndeclaredDotenv: true,
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(Error);
    const message = (error as Error).message;
    expect(
      kind === "file"
        ? message.includes(LEAVES_PROJECT)
        : message.includes("is not a regular file")
    ).toBe(true);
    expect(message).not.toContain(KEPT_VALUE);
    expect(await hackDirContents(repo)).toEqual(before);
    if (kind === "file") {
      expect(await readFile(target, "utf8")).toBe(LAYER);
    }
  }
});

/** `hack doctor` with stub `hack` and `docker`, so neither a daemon nor Docker is reached. */
async function runStubbedDoctor(opts: {
  readonly root: string;
  readonly projectRoot: string;
}): Promise<CliRun> {
  const tools = resolve(opts.root, "tools");
  await mkdir(tools);
  for (const [name, body] of [
    ["hack", "exit 0"],
    ["docker", "exit 1"],
    ["mutagen", "exit 0"],
  ] as const) {
    await writeFile(join(tools, name), `#!/bin/sh\n${body}\n`, { mode: 0o700 });
  }
  const proc = Bun.spawn(
    [
      process.execPath,
      ENTRYPOINT,
      "doctor",
      "--fix",
      "--migrate-env-config",
      "--no-interactive",
      "--path",
      opts.projectRoot,
    ],
    {
      cwd: opts.projectRoot,
      env: privateCliEnv({
        root: opts.root,
        env: {
          BUN_RUNTIME_TRANSPILER_CACHE_PATH: transpilerCache(),
          HACK_GLOBAL_CONFIG_PATH: join(opts.root, "hack-config.json"),
          HACK_HOME: join(opts.root, "hack-home"),
          HACK_LOGGER: "console",
          HACK_MUTAGEN_PATH: join(tools, "mutagen"),
          HACK_NO_INTERACTIVE: "1",
          HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK: "1",
          NO_COLOR: "1",
          PATH: `${tools}:/usr/bin:/bin`,
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { exitCode, stdout, stderr };
}

test("doctor doesn't rewrite a Compose file outside the project through a linked .hack", async () => {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "hack-env-legacy-scope-"))
  );
  tempDirs.add(root);
  const projectRoot = resolve(root, "repo");
  const outside = resolve(root, "outside");
  await mkdir(projectRoot);
  await mkdir(outside);
  const layerTarget = resolve(outside, "layer-target.yaml");
  await writeFile(layerTarget, LAYER);
  await writeFile(resolve(outside, PROJECT_COMPOSE_FILENAME), LISTED_COMPOSE);
  await writeFile(
    resolve(outside, PROJECT_CONFIG_FILENAME),
    `${JSON.stringify({ name: "env-legacy-scope", dev_host: "env-legacy-scope.hack" })}\n`
  );
  await writeFile(resolve(outside, ".env"), `KEPT_SETTING=${KEPT_VALUE}\n`);
  await symlink(layerTarget, resolve(outside, "hack.env.x.yaml"));
  await symlink(outside, resolve(projectRoot, ".hack"));
  const contents = async () =>
    Object.fromEntries(
      await Promise.all(
        (await readdir(outside))
          .sort()
          .map(
            async (name) =>
              [name, await readFile(resolve(outside, name), "base64")] as const
          )
      )
    );
  const before = await contents();

  const run = await runStubbedDoctor({ root, projectRoot });

  expect(run.exitCode).not.toBe(0);
  expect(`${run.stdout}${run.stderr}`).toContain(LEAVES_PROJECT);
  expect(`${run.stdout}${run.stderr}`).not.toContain(KEPT_VALUE);
  expect(await contents()).toEqual(before);
}, 60_000);

test("doctor doesn't rewrite Compose while a local layer links outside the project", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const target = resolve(repo.root, "outside-layer.yaml");
  await writeFile(target, LAYER);
  await symlink(target, resolve(repo.projectDir, "hack.env.local.yaml"));
  const before = await hackDirContents(repo);

  const run = await runStubbedDoctor({
    root: repo.root,
    projectRoot: repo.projectRoot,
  });

  expect(run.exitCode).not.toBe(0);
  expect(`${run.stdout}${run.stderr}`).toContain(LEAVES_PROJECT);
  expect(await hackDirContents(repo)).toEqual(before);
  expect(await readFile(target, "utf8")).toBe(LAYER);
}, 60_000);

test("a contract project with a layer linked outside the project refuses the migration", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.json"),
    `${JSON.stringify({
      version: 1,
      vars: [{ key: "KEPT_SETTING", source: "plain_env", required: false }],
    })}\n`
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );
  const target = resolve(repo.root, "outside-layer.yaml");
  await writeFile(target, LAYER);
  await symlink(target, resolve(repo.projectDir, "hack.env.staging.yaml"));
  const before = await hackDirContents(repo);

  const error = await migrateLegacyRepo(repo, {}).catch(
    (caught: unknown) => caught
  );

  expect((error as Error).message).toContain(LEAVES_PROJECT);
  expect((error as Error).message).not.toContain(KEPT_VALUE);
  expect(await hackDirContents(repo)).toEqual(before);
  expect(await readFile(target, "utf8")).toBe(LAYER);
});

const SCOPED_LEGACY_VALUE = ["synthetic", "legacy", "third", "a1c4"].join("-");
const SCOPED_GLOBAL_VALUE = ["synthetic", "tracked", "global", "a1c4"].join(
  "-"
);
const SCOPED_VALUE = ["synthetic", "tracked", "scoped", "a1c4"].join("-");

function scopedLayer(environment: string, values: string): string {
  return `version: 1\nenvironment: ${environment}\nsecretsprovider: project_key\nvalues:\n${values}`;
}

/** What each target receives for every env, so a test compares resolved runtime values. */
async function effectiveValues(
  repo: Repo,
  envNames: readonly (string | null)[]
): Promise<Record<string, unknown>> {
  const out: Record<string, unknown> = {};
  for (const envName of envNames) {
    const resolved = await resolveProjectEnvConfig({
      projectRoot: repo.projectRoot,
      projectDir: repo.projectDir,
      serviceNames: ["api"],
      envName,
    });
    out[envName ?? "default"] = {
      serviceEnv: resolved?.serviceEnv,
      hostTargetEnv: resolved?.hostTargetEnv,
    };
  }
  return out;
}

for (const refused of [
  {
    name: "a tracked service value",
    files: {
      "hack.env.default.yaml": `  global:\n    SETTING: ${SCOPED_GLOBAL_VALUE}\n  api:\n    SETTING: ${SCOPED_VALUE}\n`,
    },
    legacy: { ".env": `SETTING=${SCOPED_LEGACY_VALUE}\n` },
    reason: '"SETTING" for "api" in "default"',
  },
  {
    name: "a tracked service value equal to the global one",
    files: {
      "hack.env.default.yaml": `  global:\n    SETTING: ${SCOPED_VALUE}\n  api:\n    SETTING: ${SCOPED_VALUE}\n`,
    },
    legacy: { ".env": `SETTING=${SCOPED_LEGACY_VALUE}\n` },
    reason: '"SETTING" for "api" in "default"',
  },
  {
    name: "a tracked service value with no global one",
    files: {
      "hack.env.default.yaml": `  global: {}\n  api:\n    SETTING: ${SCOPED_VALUE}\n`,
    },
    legacy: { ".env": `SETTING=${SCOPED_LEGACY_VALUE}\n` },
    reason: '"SETTING" for "api" in "default"',
  },
  {
    name: "a tracked host value",
    files: {
      "hack.env.default.yaml": `  global:\n    SETTING: ${SCOPED_GLOBAL_VALUE}\n  host:\n    SETTING: ${SCOPED_VALUE}\n`,
    },
    legacy: { ".env": `SETTING=${SCOPED_LEGACY_VALUE}\n` },
    reason: '"SETTING" for "host" in "default"',
  },
  {
    name: "a tracked service deletion",
    files: {
      "hack.env.default.yaml": `  global:\n    SETTING: ${SCOPED_GLOBAL_VALUE}\n  api:\n    SETTING: null\n`,
    },
    legacy: { ".env": `SETTING=${SCOPED_LEGACY_VALUE}\n` },
    reason: '"SETTING" for "api" in "default"',
  },
  {
    name: "a tracked service deletion with no global value",
    files: {
      "hack.env.default.yaml": "  global: {}\n  api:\n    SETTING: null\n",
    },
    legacy: { ".env": `SETTING=${SCOPED_LEGACY_VALUE}\n` },
    reason: '"SETTING" for "api" in "default"',
  },
  {
    name: "a tracked host deletion with no global value",
    files: {
      "hack.env.default.yaml": "  global: {}\n  host:\n    SETTING: null\n",
    },
    legacy: { ".env": `SETTING=${SCOPED_LEGACY_VALUE}\n` },
    reason: '"SETTING" for "host" in "default"',
  },
  {
    name: "a tracked overlay's service value, from the base file",
    files: {
      "hack.env.default.yaml": "  global: {}\n",
      "hack.env.staging.yaml": `  global: {}\n  api:\n    SETTING: ${SCOPED_VALUE}\n`,
    },
    legacy: { ".env": `SETTING=${SCOPED_LEGACY_VALUE}\n` },
    reason: '"SETTING" for "api" in "staging"',
  },
] as const) {
  test(`a migrated value that would replace ${refused.name} refuses, and every target keeps its value`, async () => {
    const repo = await createLegacyRepo();
    for (const [name, values] of Object.entries(refused.files)) {
      await writeFile(
        resolve(repo.projectDir, name),
        scopedLayer(name.includes("staging") ? "staging" : "default", values)
      );
    }
    for (const [name, text] of Object.entries(refused.legacy)) {
      await writeFile(resolve(repo.projectDir, name), text);
    }
    const before = await effectiveValues(repo, [null, "staging"]);

    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: refused.reason,
      hidden: [SCOPED_LEGACY_VALUE, SCOPED_GLOBAL_VALUE, SCOPED_VALUE],
    });

    expect(await effectiveValues(repo, [null, "staging"])).toEqual(before);
  });
}

test("a legacy overlay's value that would replace a tracked service value in that overlay refuses", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    scopedLayer("default", "  global: {}\n")
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.staging.yaml"),
    scopedLayer(
      "staging",
      `  global: {}\n  api:\n    SETTING: ${SCOPED_VALUE}\n`
    )
  );
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `SETTING=${SCOPED_LEGACY_VALUE}\n`
  );
  const before = await effectiveValues(repo, ["staging"]);

  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '"SETTING" for "api" in "staging"',
    hidden: [SCOPED_LEGACY_VALUE, SCOPED_VALUE],
  });

  expect(await effectiveValues(repo, ["staging"])).toEqual(before);
});

test("a new overlay's migrated value that would replace a tracked base service value refuses", async () => {
  const repo = await createLegacyRepo();
  await useStagingAsDefaultOverlay(repo);
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    scopedLayer(
      "default",
      `  global: {}\n  api:\n    SETTING: ${SCOPED_VALUE}\n`
    )
  );
  await writeFile(
    resolve(repo.projectDir, ".env.staging"),
    `SETTING=${SCOPED_LEGACY_VALUE}\n`
  );

  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '"SETTING" for "api" in "staging"',
    hidden: [SCOPED_LEGACY_VALUE, SCOPED_VALUE],
  });
});

test("a migrated value that doesn't change a scoped result still migrates", async () => {
  // Equal to the scoped value, so the service keeps what it had.
  const equal = await createLegacyRepo();
  await writeFile(
    resolve(equal.projectDir, "hack.env.default.yaml"),
    scopedLayer(
      "default",
      `  global: {}\n  api:\n    SETTING: ${SCOPED_LEGACY_VALUE}\n`
    )
  );
  await writeFile(
    resolve(equal.projectDir, ".env"),
    `SETTING=${SCOPED_LEGACY_VALUE}\n`
  );
  await migrateLegacyRepo(equal, { migrateUndeclaredDotenv: true });
  expect(await readLayerValues(equal, "hack.env.local.yaml")).toEqual({
    global: { SETTING: SCOPED_LEGACY_VALUE },
  });

  // A scoped value in the same local layer outranks that layer's global value.
  const sameLayer = await createLegacyRepo();
  await writeFile(
    resolve(sameLayer.projectDir, "hack.env.default.yaml"),
    scopedLayer("default", `  global:\n    SETTING: ${SCOPED_GLOBAL_VALUE}\n`)
  );
  await writeFile(
    resolve(sameLayer.projectDir, "hack.env.local.yaml"),
    scopedLayer(
      "default",
      `  global: {}\n  api:\n    SETTING: ${SCOPED_VALUE}\n`
    )
  );
  await writeFile(
    resolve(sameLayer.projectDir, ".env"),
    `SETTING=${SCOPED_LEGACY_VALUE}\n`
  );
  await migrateLegacyRepo(sameLayer, { migrateUndeclaredDotenv: true });
  const kept = await effectiveValues(sameLayer, [null]);
  expect(kept.default).toMatchObject({
    serviceEnv: { api: { SETTING: SCOPED_VALUE } },
    hostTargetEnv: { global: { SETTING: SCOPED_LEGACY_VALUE } },
  });

  // Another key's scoped value is untouched, and an unscoped target gets the new value.
  const other = await createLegacyRepo();
  await writeFile(
    resolve(other.projectDir, "hack.env.default.yaml"),
    scopedLayer("default", `  global: {}\n  api:\n    OTHER: ${SCOPED_VALUE}\n`)
  );
  await writeFile(
    resolve(other.projectDir, ".env"),
    `SETTING=${SCOPED_LEGACY_VALUE}\n`
  );
  await migrateLegacyRepo(other, { migrateUndeclaredDotenv: true });
  const moved = await effectiveValues(other, [null]);
  expect(moved.default).toMatchObject({
    serviceEnv: { api: { OTHER: SCOPED_VALUE, SETTING: SCOPED_LEGACY_VALUE } },
    hostTargetEnv: { global: { SETTING: SCOPED_LEGACY_VALUE } },
  });
});

/** A repo with an empty tracked layer, and a secret set in `scope` through the real writer. */
async function repoWithScopedSecret(opts: {
  readonly plaintext: string;
  readonly local: boolean;
}): Promise<Repo> {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    scopedLayer("default", `  global:\n    SETTING: ${SCOPED_GLOBAL_VALUE}\n`)
  );
  await setProjectEnvValue({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    envName: null,
    scope: "api",
    key: "SETTING",
    value: opts.plaintext,
    secret: true,
    local: opts.local,
  });
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `SETTING=${SCOPED_LEGACY_VALUE}\n`
  );
  return repo;
}

async function migrateWithServices(
  repo: Repo,
  serviceNames: readonly string[]
): Promise<unknown> {
  return await migrateLegacyProjectEnv({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    projectName: "env-legacy-scope",
    serviceNames: [...serviceNames],
    materialize: false,
    migrateUndeclaredDotenv: true,
  }).catch((caught: unknown) => caught);
}

test("scoped coverage: both a service and a host value in one layer are named, and every target keeps its value", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    scopedLayer(
      "default",
      `  global:\n    SETTING: ${SCOPED_GLOBAL_VALUE}\n  api:\n    SETTING: ${SCOPED_VALUE}\n  host:\n    SETTING: host-${SCOPED_VALUE}\n`
    )
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `SETTING=${SCOPED_LEGACY_VALUE}\n`
  );
  const before = await effectiveValues(repo, [null]);

  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason:
      '"SETTING" for "api" in "default", "SETTING" for "host" in "default"',
    hidden: [SCOPED_LEGACY_VALUE, SCOPED_GLOBAL_VALUE, SCOPED_VALUE],
  });

  expect(await effectiveValues(repo, [null])).toEqual(before);
  expect(before.default).toMatchObject({
    serviceEnv: { api: { SETTING: SCOPED_VALUE } },
    hostTargetEnv: {
      api: { SETTING: `host-${SCOPED_VALUE}` },
      global: { SETTING: `host-${SCOPED_VALUE}` },
    },
  });
});

test("scoped coverage: a Compose service named host is treated as a service, not the host scope", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  host:\n    image: alpine:3.20\n    env_file:\n      - path: .env\n        required: false\n"
  );
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    scopedLayer(
      "default",
      `  global:\n    SETTING: ${SCOPED_GLOBAL_VALUE}\n  host:\n    SETTING: ${SCOPED_VALUE}\n`
    )
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `SETTING=${SCOPED_LEGACY_VALUE}\n`
  );

  // The projection that differs: with a service named host, the global host target
  // doesn't read the host scope.
  const resolved = await resolveProjectEnvConfig({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    serviceNames: ["host"],
    envName: null,
  });
  expect(resolved?.serviceEnv.host?.SETTING).toBe(SCOPED_VALUE);
  expect(resolved?.hostTargetEnv.global?.SETTING).toBe(SCOPED_GLOBAL_VALUE);

  const result = await migrateWithServices(repo, ["host"]);

  expect(result).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  expect((result as Error).message).toContain(
    '"SETTING" for "host" in "default"'
  );
  expect(await readdir(repo.projectDir)).not.toContain("hack.env.local.yaml");
});

test("scoped coverage: a migrated value that would replace a scoped secret refuses, showing neither value", async () => {
  const plaintext = `secret-${SCOPED_VALUE}`;
  const repo = await repoWithScopedSecret({ plaintext, local: false });
  const layer = await readFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    "utf8"
  );
  expect(layer).toContain("secure:");
  expect(layer).not.toContain(plaintext);

  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '"SETTING" for "api" in "default"',
    hidden: [plaintext, SCOPED_LEGACY_VALUE, "v1:"],
  });

  expect(await effectiveValues(repo, [null])).toMatchObject({
    default: { serviceEnv: { api: { SETTING: plaintext } } },
  });
});

test("scoped coverage: a scoped secret that opens to the migrated value still migrates", async () => {
  const repo = await repoWithScopedSecret({
    plaintext: SCOPED_LEGACY_VALUE,
    local: false,
  });

  expect(await migrateWithServices(repo, ["api"])).not.toBeInstanceOf(Error);
  expect(await effectiveValues(repo, [null])).toMatchObject({
    default: { serviceEnv: { api: { SETTING: SCOPED_LEGACY_VALUE } } },
  });
});

test("scoped coverage: a scoped secret in the same local layer outranks the migrated global value", async () => {
  const plaintext = `secret-${SCOPED_VALUE}`;
  const repo = await repoWithScopedSecret({ plaintext, local: true });

  expect(await migrateWithServices(repo, ["api"])).not.toBeInstanceOf(Error);
  expect(await effectiveValues(repo, [null])).toMatchObject({
    default: {
      serviceEnv: { api: { SETTING: plaintext } },
      hostTargetEnv: { global: { SETTING: SCOPED_LEGACY_VALUE } },
    },
  });
});

test("scoped coverage: a value under a scope Compose doesn't know refuses, naming that scope", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    scopedLayer(
      "default",
      `  global: {}\n  retired-worker:\n    SETTING: ${SCOPED_VALUE}\n`
    )
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `SETTING=${SCOPED_LEGACY_VALUE}\n`
  );

  await expectMigrationRefusal({
    repo,
    code: "E_CONFIG_INVALID",
    reason: '"SETTING" for "retired-worker" in "default"',
    hidden: [SCOPED_LEGACY_VALUE, SCOPED_VALUE],
  });
});

test("a layer with an invalid scope name refuses as unreadable, before the scoped-value check or any write", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    scopedLayer(
      "default",
      `  global: {}\n  "Bad Scope!":\n    SETTING: ${SCOPED_VALUE}\n`
    )
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `SETTING=${SCOPED_LEGACY_VALUE}\n`
  );
  const entries = await readdir(repo.projectDir);

  const result = await migrateWithServices(repo, ["api"]);

  expect(result).toBeInstanceOf(LegacyDotenvMigrationRefusalError);
  expect((result as Error).message).toContain(
    "an env layer can't be read or resolved"
  );
  expect((result as Error).message).not.toContain(SCOPED_VALUE);
  expect((result as Error).message).not.toContain(SCOPED_LEGACY_VALUE);
  expect(await readdir(repo.projectDir)).toEqual(entries);
});

for (const [name, defaultValues] of [
  ["no value", "  global: {}\n"],
  ["a scoped deletion", "  global: {}\n  api:\n    KEPT_SETTING: null\n"],
] as const) {
  test(`outside git, a local layer that is the \`local\` overlay refuses, with ${name} in the base layer`, async () => {
    // Base values written to this file would reach `--env local`, not the default env.
    const repo = await createLegacyRepo();
    await writeFile(
      resolve(repo.projectDir, "hack.env.default.yaml"),
      scopedLayer("default", defaultValues)
    );
    await writeFile(
      resolve(repo.projectDir, "hack.env.local.yaml"),
      LAYER_EMPTY.replace("environment: default", "environment: local")
    );
    await writeFile(
      resolve(repo.projectDir, ".env"),
      `KEPT_SETTING=${KEPT_VALUE}\n`
    );

    await expectMigrationRefusal({
      repo,
      code: "E_CONFIG_INVALID",
      reason: "hack.env.local.yaml is this project's `local` env overlay",
      hidden: [KEPT_VALUE],
    });
  });
}

test("outside git, setting that local layer's environment to default, as the refusal says, lets the migration deliver", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  await writeFile(resolve(repo.projectDir, "hack.env.local.yaml"), LAYER_EMPTY);
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    LISTED_COMPOSE
  );
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `KEPT_SETTING=${KEPT_VALUE}\n`
  );

  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });

  expect(migrated.retainedEnvFiles).toEqual([]);
  const resolved = await resolveProjectEnvConfig({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    serviceNames: ["api"],
    envName: null,
  });
  expect(resolved?.hostTargetEnv.global?.KEPT_SETTING).toBe(KEPT_VALUE);
});

test("in git, a tracked local layer still in the working tree gets the tracked-layer refusal", async () => {
  const repo = await createLegacyRepo();
  await git({ repo, args: ["init", "-q"] });
  const localPath = resolve(repo.projectDir, "hack.env.local.yaml");
  await writeFile(localPath, LAYER);
  await git({ repo, args: ["add", "-f", ".hack/hack.env.local.yaml"] });
  await writeFile(
    resolve(repo.projectDir, ".env"),
    `OTHER_SETTING=${KEPT_VALUE}\n`
  );

  await expectMigrationRefusal({
    repo,
    code: "E_PATH_CONFLICT",
    reason: `git tracks the machine-local env layer ${localPath}`,
    hidden: [KEPT_VALUE],
  });
}, 60_000);

test("cleanup keeps a legacy file holding a value its env doesn't receive, naming the key, and offers one it does", async () => {
  const repo = await writeTeammateCheckout();
  const envPath = resolve(repo.projectDir, ".env");
  const collect = (
    delivered: string | null,
    interpolated: readonly string[] = []
  ) =>
    collectLegacyProjectEnvCleanupCandidates({
      projectRoot: repo.projectRoot,
      projectDir: repo.projectDir,
      overlayNames: [],
      materialize: false,
      deliveredValues: new Map([
        [
          envPath,
          new Map(delivered === null ? [] : [["KEPT_SETTING", delivered]]),
        ],
      ]),
      configCleanupCandidates: [],
      composeEnvFileReferences: [],
      composeInterpolatedKeys: new Map([[envPath, new Set(interpolated)]]),
    });

  const undelivered = await collect(null);
  expect(undelivered.retainedEnvFiles).toEqual([
    { path: envPath, keys: ["KEPT_SETTING"], reason: "undelivered" },
  ]);
  expect(undelivered.allowed).not.toContain(envPath);
  expect(undelivered.blocked).not.toContain(envPath);
  expect(JSON.stringify(undelivered)).not.toContain(KEPT_VALUE);

  const different = await collect("another-value");
  expect(different.retainedEnvFiles).toEqual([
    { path: envPath, keys: ["KEPT_SETTING"], reason: "undelivered" },
  ]);

  const delivered = await collect(KEPT_VALUE);
  expect(delivered.retainedEnvFiles).toEqual([]);
  expect(delivered.allowed).toContain(envPath);

  // Delivered only to a service, a key Compose interpolates still needs the file.
  const interpolated = await collect(KEPT_VALUE, ["KEPT_SETTING"]);
  expect(interpolated.retainedEnvFiles).toEqual([
    { path: envPath, keys: ["KEPT_SETTING"], reason: "compose_interpolation" },
  ]);
  expect(interpolated.allowed).not.toContain(envPath);
  expect(JSON.stringify(interpolated)).not.toContain(KEPT_VALUE);
});

test("a migrated legacy file whose values its env now receives isn't retained, and waits on its Compose listing", async () => {
  const repo = await writeTeammateCheckout();
  await writeFile(
    resolve(repo.projectDir, PROJECT_COMPOSE_FILENAME),
    LISTED_COMPOSE
  );

  const migrated = await migrateLegacyRepo(repo, {
    migrateUndeclaredDotenv: true,
  });

  const resolved = await resolveProjectEnvConfig({
    projectRoot: repo.projectRoot,
    projectDir: repo.projectDir,
    serviceNames: ["api"],
    envName: null,
  });
  expect(resolved?.hostTargetEnv.global?.KEPT_SETTING).toBe(KEPT_VALUE);
  const envPath = resolve(repo.projectDir, ".env");
  expect(migrated.retainedEnvFiles).toEqual([]);
  expect(migrated.blockedCleanupCandidates).toContain(envPath);
  expect(migrated.cleanupCandidates).not.toContain(envPath);
});

test("a .hack/.env linked outside the project is reported unreadable, never read (HACK-2165)", async () => {
  const repo = await createLegacyRepo();
  await writeFile(
    resolve(repo.projectDir, "hack.env.default.yaml"),
    LAYER_EMPTY
  );
  const outside = resolve(repo.root, "outside.env");
  await writeFile(outside, "OUTSIDE_ONLY_KEY=synthetic-outside\n");
  await symlink(outside, resolve(repo.projectDir, ".env"));
  expect(await unmigratedIn(repo)).toEqual({
    keys: [],
    malformedCount: 0,
    unreadableFiles: [".env"],
  });
});
