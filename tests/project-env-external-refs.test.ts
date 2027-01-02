/**
 * External secret references in env layers (HACK-2882, first part): the
 * stored shape, and that every command either refuses by name or lists
 * without resolving. No provider exists yet, so nothing may start one.
 *
 * Every reference, key and value here is synthetic. The `op` on PATH is a
 * fake that only records that it was started.
 */
import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { delimiter, join, relative, resolve } from "node:path";
import { YAML } from "bun";
import { PROJECT_ENV_KEY_FILENAME } from "../src/constants.ts";
import {
  classifyMaterializedDotenv,
  hydrateProjectEnvLocalLayer,
  inspectProjectEnvMaterialization,
  materializeProjectEnv,
  parseProjectEnvConfigText,
  protectProjectEnvEntries,
  resolveProjectEnvConfig,
  resolveProjectEnvConfigPath,
  resolveProjectEnvExternalEntries,
  resolveProjectEnvLocalConfigPath,
  resolveProjectEnvMetadata,
  resolveProjectEnvMetadataWithPlaintext,
  resolveProjectEnvValue,
  setProjectEnvValue,
  unsetProjectEnvValue,
} from "../src/lib/project-env-config.ts";
import { resolveEnvMeta } from "../src/lib/project-meta.ts";
import { runFixtureGit } from "./helpers/fixture-git.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const ENTRYPOINT = resolve(import.meta.dir, "..", "index.ts");
const CLI_TEST_TIMEOUT_MS = 60_000;
const REFERENCE = "op://synthetic-vault/synthetic-item/field";
const OTHER_REFERENCE = "op://synthetic-vault/other-item/field";
const VAULT_WORD = "synthetic-vault";
const SERVICES = ["api", "web"] as const;

const roots: string[] = [];

afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
  Reflect.deleteProperty(process.env, "HACK_ENV_SECRET_KEY");
});

type Values = Record<string, Record<string, unknown>>;

async function createProject(values: Values, version: 1 | 2 = 1) {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-env-ref-")));
  roots.push(root);
  const projectRoot = resolve(root, "repo");
  const projectDir = resolve(projectRoot, ".hack");
  const fakeBin = resolve(root, "fake-bin");
  const providerMarker = resolve(root, "provider-started");
  await mkdir(projectDir, { recursive: true });
  await mkdir(fakeBin, { recursive: true });
  await writeFile(
    resolve(fakeBin, "op"),
    `#!/bin/sh\necho started >> "${providerMarker}"\nexit 1\n`
  );
  await chmod(resolve(fakeBin, "op"), 0o755);
  await writeFile(
    resolve(projectDir, "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:3.20\n  web:\n    image: alpine:3.20\n"
  );
  await writeFile(
    resolve(projectDir, "hack.config.json"),
    `${JSON.stringify({ name: "env-ref", dev_host: "env-ref.hack" })}\n`
  );
  await writeFile(
    resolve(projectRoot, ".gitignore"),
    `${PROJECT_ENV_KEY_FILENAME}\n`
  );
  const project = { root, projectRoot, projectDir, fakeBin, providerMarker };
  await writeLayer(project, values, { version });
  return project;
}

type Project = Awaited<ReturnType<typeof createProject>>;

function basePath(project: Project): string {
  return resolveProjectEnvConfigPath({
    projectDir: project.projectDir,
    envName: null,
  });
}

function localPath(project: Project): string {
  return resolveProjectEnvLocalConfigPath({
    projectDir: project.projectDir,
    envName: null,
  });
}

async function writeLayer(
  project: Pick<Project, "projectDir">,
  values: Values,
  opts: { readonly version?: 1 | 2; readonly local?: boolean } = {}
): Promise<void> {
  const path = opts.local
    ? resolveProjectEnvLocalConfigPath({
        projectDir: project.projectDir,
        envName: null,
      })
    : resolveProjectEnvConfigPath({
        projectDir: project.projectDir,
        envName: null,
      });
  await writeFile(
    path,
    YAML.stringify({
      version: opts.version ?? 1,
      ...(opts.version === 2 ? { id: "oKGio6SlpqeoqaqrrK2urw" } : {}),
      environment: "default",
      secretsprovider: "project_key",
      values,
    })
  );
}

async function storedValues(path: string): Promise<Values> {
  const parsed = YAML.parse(await readFile(path, "utf8")) as {
    values: Values;
  };
  return parsed.values;
}

function target(project: Project) {
  return {
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: null,
    serviceNames: SERVICES,
  };
}

async function refusal(run: () => Promise<unknown>): Promise<Error> {
  const caught = await run().then(
    () => null,
    (error: unknown) => error
  );
  expect(caught).toBeInstanceOf(Error);
  expect(caught).toMatchObject({ code: "E_ENV_SOURCE_UNAVAILABLE" });
  const error = caught as Error;
  // Names and providers only: never the reference, which can name a vault.
  expect(error.message).not.toContain(VAULT_WORD);
  expect(error.message).not.toContain("//");
  return error;
}

async function keyExists(project: Project): Promise<boolean> {
  return await Bun.file(
    resolve(project.projectRoot, PROJECT_ENV_KEY_FILENAME)
  ).exists();
}

async function providerStarted(project: Project): Promise<boolean> {
  return await Bun.file(project.providerMarker).exists();
}

async function runHack(project: Project, args: readonly string[]) {
  const proc = Bun.spawn([process.execPath, ENTRYPOINT, ...args], {
    cwd: project.projectRoot,
    env: privateCliEnv({
      root: project.root,
      env: {
        HACK_GLOBAL_CONFIG_PATH: join(project.root, "hack-config.json"),
        HACK_HOME: join(project.root, "hack-home"),
        HACK_NO_INTERACTIVE: "1",
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
        HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK: "1",
        NO_COLOR: "1",
        // The only `op` these commands may find is this test's own fake.
        HACK_OP_PATH: join(project.fakeBin, "op"),
        PATH: [project.fakeBin, process.env.PATH ?? "/usr/bin:/bin"].join(
          delimiter
        ),
      },
    }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { stdout, stderr, exitCode };
}

/** `--show-values` works only in an interactive terminal, so give it one. */
async function runHackInTerminal(
  project: Project,
  args: readonly string[]
): Promise<string> {
  let output = "";
  const ended = Promise.withResolvers<void>();
  const terminal: Bun.TerminalOptions = {
    cols: 200,
    rows: 40,
    data(_terminal, data) {
      output += new TextDecoder().decode(data);
    },
    exit() {
      ended.resolve();
    },
  };
  const child = Bun.spawn([process.execPath, ENTRYPOINT, ...args], {
    cwd: project.projectRoot,
    env: privateCliEnv({
      root: project.root,
      env: {
        HACK_GLOBAL_CONFIG_PATH: join(project.root, "hack-config.json"),
        HACK_HOME: join(project.root, "hack-home"),
        HACK_NO_INTERACTIVE: undefined,
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
        HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK: "1",
        NO_COLOR: "1",
        // The only `op` these commands may find is this test's own fake.
        HACK_OP_PATH: join(project.fakeBin, "op"),
        PATH: [project.fakeBin, process.env.PATH ?? "/usr/bin:/bin"].join(
          delimiter
        ),
      },
    }),
    terminal,
    timeout: 20_000,
  });
  try {
    expect(await child.exited).toBe(0);
    // Process exit can precede the final PTY data callback.
    const timeout = setTimeout(() => {
      ended.reject(new Error("PTY output did not end within 5 seconds"));
    }, 5000);
    try {
      await ended.promise;
    } finally {
      clearTimeout(timeout);
    }
    return output;
  } finally {
    child.kill("SIGKILL");
    await child.exited;
    child.terminal?.close();
  }
}

function parse(text: string) {
  return parseProjectEnvConfigText({
    path: "hack.env.default.yaml",
    environment: "default",
    text,
  });
}

function layerText(value: unknown, version: 1 | 2 = 1): string {
  return YAML.stringify({
    version,
    ...(version === 2 ? { id: "oKGio6SlpqeoqaqrrK2urw" } : {}),
    environment: "default",
    secretsprovider: "project_key",
    values: { global: { API_TOKEN: value } },
  });
}

test("a stored value is a scalar, a secure value or a reference, and never two of them", () => {
  for (const version of [1, 2] as const) {
    const read = parse(layerText({ ref: REFERENCE }, version));
    expect(read.parseError).toBeUndefined();
    expect(read.config.values.global?.API_TOKEN).toEqual({ ref: REFERENCE });
  }
  for (const accepted of [
    "op://v/i/f",
    "op:x",
    "vault2:kv/data/app#token",
    `op://${"a".repeat(1000)}`,
  ]) {
    const read = parse(layerText({ ref: accepted }));
    expect(read.parseError).toBeUndefined();
    expect(read.config.values.global?.API_TOKEN).toEqual({ ref: accepted });
  }
  for (const refused of [
    { ref: REFERENCE, secure: "v1:a:b:c" },
    { ref: REFERENCE, note: "extra" },
    { ref: "" },
    { ref: "op:" },
    { ref: "op: spaced" },
    { ref: "no-provider" },
    { ref: "Op://v/i/f" },
    { ref: "1p://v/i/f" },
    { ref: "op://v/i/f\nSECOND" },
    { ref: "op://v/i/\u0000f" },
    { ref: `op://${"a".repeat(1024)}` },
    { ref: 7 },
    { ref: null },
    { ref: ["op://v/i/f"] },
    { reference: REFERENCE },
  ]) {
    const read = parse(layerText(refused));
    expect(read.parseError).toBeDefined();
    // A refused layer hands out nothing from the file.
    expect(read.config.values.global?.API_TOKEN).toBeUndefined();
  }
});

test("a refused reference is reported without echoing its text", () => {
  const read = parse(layerText({ ref: `op://${VAULT_WORD}/item\nfield` }));
  expect(read.parseError).toBeDefined();
  expect(read.parseError).not.toContain(VAULT_WORD);
});

test("metadata lists a reference as sensitive and external without reading a key", async () => {
  const project = await createProject({
    global: { PLAIN: "plain", API_TOKEN: { ref: REFERENCE } },
    api: { DB_PASS: { ref: OTHER_REFERENCE } },
  });
  const metadata = await resolveProjectEnvMetadata(target(project));
  expect(metadata?.effectiveMetadata.api?.API_TOKEN).toEqual({
    scope: "global",
    secret: true,
    external: { provider: "op" },
  });
  expect(metadata?.effectiveMetadata.api?.DB_PASS).toEqual({
    scope: "api",
    secret: true,
    external: { provider: "op" },
  });
  expect(metadata?.effectiveMetadata.web?.PLAIN).toEqual({
    scope: "global",
    secret: false,
  });
  expect(JSON.stringify(metadata?.effectiveMetadata)).not.toContain(VAULT_WORD);

  // The plaintext view never treats a reference as a plaintext value.
  const withPlaintext = await resolveProjectEnvMetadataWithPlaintext({
    ...target(project),
    scope: "api",
  });
  expect(withPlaintext?.plaintextValues).toEqual({ PLAIN: "plain" });
  expect(await keyExists(project)).toBe(false);
});

test("a command that would hand out values refuses once, naming every reference", async () => {
  const project = await createProject({
    global: { PLAIN: "plain", API_TOKEN: { ref: REFERENCE } },
    web: { WEB_TOKEN: { ref: "vault2:kv/data/web#token" } },
  });
  const error = await refusal(() => resolveProjectEnvConfig(target(project)));
  expect(error.message).toContain("API_TOKEN (op)");
  expect(error.message).toContain("WEB_TOKEN (vault2)");
  expect(error.message).toContain("hack env set --local");

  await refusal(() =>
    resolveProjectEnvValue({ ...target(project), key: "API_TOKEN" })
  );
  await refusal(() =>
    resolveProjectEnvValue({
      ...target(project),
      scope: "web",
      key: "WEB_TOKEN",
    })
  );
  // A key that is not a reference still reads.
  expect(
    await resolveProjectEnvValue({ ...target(project), key: "PLAIN" })
  ).toEqual({ value: "plain" });

  await refusal(() => materializeProjectEnv(target(project)));
  expect(await Bun.file(resolve(project.projectDir, ".env")).exists()).toBe(
    false
  );
  expect(await keyExists(project)).toBe(false);
});

test("one name given to two providers in different scopes is reported as two pairs", async () => {
  const project = await createProject({
    api: { TOKEN: { ref: REFERENCE } },
    web: { TOKEN: { ref: "vault2:kv/data/web#token" } },
  });
  const error = await refusal(() => resolveProjectEnvConfig(target(project)));
  expect(error.message).toContain("TOKEN (op)");
  expect(error.message).toContain("TOKEN (vault2)");
});

test("a host reference blocks only while it wins for a host target", async () => {
  const project = await createProject({
    host: { TOKEN: { ref: REFERENCE } },
  });
  // Nothing replaces it: host commands would receive it, so it refuses.
  const error = await refusal(() => resolveProjectEnvConfig(target(project)));
  expect(error.message).toContain("TOKEN (op)");

  // A later layer's global value wins for every host target (layers first,
  // then scope), so the reference is delivered nowhere.
  await writeLayer(
    project,
    { global: { TOKEN: "local-value" } },
    { local: true }
  );
  const config = await resolveProjectEnvConfig(target(project));
  expect(config?.hostTargetEnv.global?.TOKEN).toBe("local-value");
  expect(config?.hostTargetEnv.api?.TOKEN).toBe("local-value");
  expect(config?.globalEnv.TOKEN).toBe("local-value");
  // The bare host scope is not a delivered map and never holds the reference.
  expect(config?.hostEnv).toEqual({});

  // A later layer's removal marker, in either scope, removes the name from
  // every host target, so the reference is delivered nowhere.
  for (const scope of ["global", "host"]) {
    await writeLayer(project, { [scope]: { TOKEN: null } }, { local: true });
    const removed = await resolveProjectEnvConfig(target(project));
    expect(removed?.hostTargetEnv.global).toEqual({});
    expect(removed?.hostTargetEnv.api).toEqual({});
    expect(removed?.globalEnv).toEqual({});
  }
});

test("a project with no encrypted value never touches the project key", async () => {
  const project = await createProject({
    global: { PLAIN: "plain", API_TOKEN: { ref: REFERENCE } },
  });
  // A leftover key that cannot be read as a file at all. Anything that
  // looked for the key would fail on it.
  await mkdir(resolve(project.projectRoot, PROJECT_ENV_KEY_FILENAME));

  const view = await resolveProjectEnvConfig({
    ...target(project),
    external: "omit",
  });
  expect(view?.globalEnv).toEqual({ PLAIN: "plain" });
  expect(
    (await resolveProjectEnvMetadata(target(project)))?.effectiveMetadata.api
      ?.API_TOKEN?.external
  ).toEqual({ provider: "op" });
  await refusal(() => resolveProjectEnvConfig(target(project)));
  expect(
    await resolveProjectEnvValue({ ...target(project), key: "PLAIN" })
  ).toEqual({ value: "plain" });

  await hydrateProjectEnvLocalLayer({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: null,
    scope: "global",
    entries: new Map([["API_TOKEN", "hydrated-local"]]),
    secret: false,
  });
  const config = await resolveProjectEnvConfig(target(project));
  expect(config?.globalEnv).toEqual({
    PLAIN: "plain",
    API_TOKEN: "hydrated-local",
  });
});

test("a reference is refused before a missing key is noticed", async () => {
  // Ciphertext with no key anywhere, next to a reference: the refusal is
  // about the reference, which is checked before any key is looked for.
  const project = await createProject({
    global: {
      SEALED: { secure: "v1:synthetic:synthetic:synthetic" },
      API_TOKEN: { ref: REFERENCE },
    },
  });
  const error = await refusal(() => resolveProjectEnvConfig(target(project)));
  expect(error.message).toContain("API_TOKEN (op)");
  expect(error.message).not.toContain("SEALED");
});

test("the references of each delivered map are listed without a key or a value", async () => {
  const project = await createProject({
    global: { PLAIN: "plain", SHARED: { ref: REFERENCE } },
    api: { API_TOKEN: { ref: OTHER_REFERENCE } },
    host: { HOST_ONLY: { ref: "op://synthetic-vault/host-item/field" } },
  });
  // A key path that cannot be read: listing must not look for it.
  await mkdir(resolve(project.projectRoot, PROJECT_ENV_KEY_FILENAME));
  const entries = await resolveProjectEnvExternalEntries(target(project));
  // What Compose services receive: the host scope takes no part.
  expect(entries?.compose.global).toEqual({ SHARED: REFERENCE });
  expect(entries?.compose.api).toEqual({
    SHARED: REFERENCE,
    API_TOKEN: OTHER_REFERENCE,
  });
  expect(entries?.compose.web).toEqual({ SHARED: REFERENCE });
  // What host commands receive: the host scope on top.
  expect(entries?.host.global).toEqual({
    SHARED: REFERENCE,
    HOST_ONLY: "op://synthetic-vault/host-item/field",
  });
  expect(entries?.host.api).toEqual({
    SHARED: REFERENCE,
    API_TOKEN: OTHER_REFERENCE,
    HOST_ONLY: "op://synthetic-vault/host-item/field",
  });
  // Every map the resolver builds is listed, and no other.
  const config = await resolveProjectEnvConfig({
    ...target(project),
    external: "omit",
  });
  expect(Object.keys(entries?.compose ?? {}).sort()).toEqual(
    ["global", ...Object.keys(config?.serviceEnv ?? {})].sort()
  );
  expect(config?.externalEntries).toEqual(entries as never);

  // A later layer's plain value takes the reference out of the list.
  await writeLayer(project, { global: { SHARED: "local" } }, { local: true });
  const overridden = await resolveProjectEnvExternalEntries(target(project));
  expect(overridden?.compose.global).toBeUndefined();
  expect(overridden?.compose.api).toEqual({ API_TOKEN: OTHER_REFERENCE });
});

test("values a command already resolved are delivered, and only those", async () => {
  const project = await createProject({
    global: { PLAIN: "plain", SHARED: { ref: REFERENCE } },
    api: { API_TOKEN: { ref: OTHER_REFERENCE } },
  });
  const resolved = new Map([[REFERENCE, "resolved-shared"]]);

  // One reference still has no value: the default refuses, and names only it.
  const error = await refusal(() =>
    resolveProjectEnvConfig({ ...target(project), externalValues: resolved })
  );
  expect(error.message).toContain("API_TOKEN (op)");
  expect(error.message).not.toContain("SHARED");

  // In the unresolved view the one with a value is delivered; the other is
  // left out, and the result still says it is a reference.
  const partial = await resolveProjectEnvConfig({
    ...target(project),
    external: "omit",
    externalValues: resolved,
  });
  expect(partial?.globalEnv).toEqual({
    PLAIN: "plain",
    SHARED: "resolved-shared",
  });
  expect(partial?.serviceEnv.api).toEqual({
    PLAIN: "plain",
    SHARED: "resolved-shared",
  });
  expect(partial?.externalEntries.compose.api).toEqual({
    SHARED: REFERENCE,
    API_TOKEN: OTHER_REFERENCE,
  });

  // With every value present nothing refuses and every map is complete.
  resolved.set(OTHER_REFERENCE, "resolved-api");
  const complete = await resolveProjectEnvConfig({
    ...target(project),
    externalValues: resolved,
  });
  expect(complete?.serviceEnv.api).toEqual({
    PLAIN: "plain",
    SHARED: "resolved-shared",
    API_TOKEN: "resolved-api",
  });
  expect(complete?.serviceEnv.web).toEqual({
    PLAIN: "plain",
    SHARED: "resolved-shared",
  });
  expect(complete?.hostTargetEnv.global).toEqual({
    PLAIN: "plain",
    SHARED: "resolved-shared",
  });
  expect(await keyExists(project)).toBe(false);
});

test("the unresolved view keeps ordinary values and leaves references out", async () => {
  const project = await createProject({
    global: { PLAIN: "plain", API_TOKEN: { ref: REFERENCE } },
    api: { PORT: 8080 },
  });
  const view = await resolveProjectEnvConfig({
    ...target(project),
    external: "omit",
  });
  expect(view?.globalEnv).toEqual({ PLAIN: "plain" });
  expect(view?.serviceEnv.api).toEqual({ PLAIN: "plain", PORT: "8080" });
  expect(view?.effectiveMetadata.api?.API_TOKEN?.external).toEqual({
    provider: "op",
  });
  expect(JSON.stringify(view?.globalEnv)).not.toContain("op:");
});

test("a machine-local value for the same name replaces the reference", async () => {
  const project = await createProject({
    global: { API_TOKEN: { ref: REFERENCE } },
  });
  await refusal(() => resolveProjectEnvConfig(target(project)));
  await setProjectEnvValue({
    ...target(project),
    local: true,
    scope: "global",
    key: "API_TOKEN",
    value: "local-value",
    secret: false,
  });
  const config = await resolveProjectEnvConfig(target(project));
  expect(config?.globalEnv.API_TOKEN).toBe("local-value");
  expect(config?.effectiveMetadata.api?.API_TOKEN).toEqual({
    scope: "global",
    secret: false,
  });
  // The shared layer still holds the reference.
  expect((await storedValues(basePath(project))).global?.API_TOKEN).toEqual({
    ref: REFERENCE,
  });
});

test("a reference in a narrower scope refuses even when the global value is ordinary", async () => {
  const project = await createProject({
    global: { API_TOKEN: "global-value" },
    api: { API_TOKEN: { ref: REFERENCE } },
  });
  const error = await refusal(() => resolveProjectEnvConfig(target(project)));
  expect(error.message).toContain("API_TOKEN (op)");
});

test("writers keep a reference as stored while changing the entries next to it", async () => {
  for (const version of [1, 2] as const) {
    const project = await createProject(
      {
        global: { API_TOKEN: { ref: REFERENCE }, PLAIN: "plain" },
        api: { DB_PASS: { ref: OTHER_REFERENCE } },
      },
      version
    );
    await setProjectEnvValue({
      ...target(project),
      scope: "global",
      key: "ADDED",
      value: "added",
      secret: false,
    });
    await unsetProjectEnvValue({
      ...target(project),
      scope: "global",
      key: "PLAIN",
    });
    const values = await storedValues(basePath(project));
    expect(values.global).toEqual({
      API_TOKEN: { ref: REFERENCE },
      ADDED: "added",
    });
    expect(values.api).toEqual({ DB_PASS: { ref: OTHER_REFERENCE } });
    // Plain writes next to a reference need no key and create none.
    expect(await keyExists(project)).toBe(false);

    // Removing a reference is an ordinary unset.
    await unsetProjectEnvValue({
      ...target(project),
      scope: "api",
      key: "DB_PASS",
    });
    expect(
      (await storedValues(basePath(project))).api?.DB_PASS
    ).toBeUndefined();
  }
});

test("protect encrypts plaintext beside a reference and leaves the reference alone", async () => {
  const project = await createProject({
    global: { API_TOKEN: { ref: REFERENCE }, TO_PROTECT: "plain-secret" },
  });
  const changed = await protectProjectEnvEntries({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: null,
    targets: [{ key: "TO_PROTECT" }],
  });
  expect(changed.map((entry) => entry.key)).toEqual(["TO_PROTECT"]);
  const values = await storedValues(basePath(project));
  expect(values.global?.API_TOKEN).toEqual({ ref: REFERENCE });
  expect(values.global?.TO_PROTECT).toHaveProperty("secure");

  // Naming the reference itself changes nothing: it holds no plaintext.
  const before = await readFile(basePath(project), "utf8");
  const again = await protectProjectEnvEntries({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: null,
    targets: [{ key: "API_TOKEN" }],
  }).then(
    (entries) => entries.map((entry) => entry.key),
    () => "refused"
  );
  expect(again === "refused" || again.length === 0).toBe(true);
  expect(await readFile(basePath(project), "utf8")).toBe(before);
});

test("hydrating the local layer stores the local value and keeps the shared reference", async () => {
  const project = await createProject({
    api: { DB_PASS: { ref: REFERENCE } },
  });
  await hydrateProjectEnvLocalLayer({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: null,
    scope: "api",
    entries: new Map([["DB_PASS", "hydrated-local"]]),
    secret: false,
  });
  expect((await storedValues(basePath(project))).api?.DB_PASS).toEqual({
    ref: REFERENCE,
  });
  expect((await storedValues(localPath(project))).api?.DB_PASS).toBe(
    "hydrated-local"
  );
  const config = await resolveProjectEnvConfig(target(project));
  expect(config?.serviceEnv.api?.DB_PASS).toBe("hydrated-local");
});

test("project metadata and the materialization inspection look without resolving", async () => {
  const project = await createProject({ global: { PLAIN: "plain" } });
  await materializeProjectEnv(target(project));
  const dotenv = resolve(project.projectDir, ".env");
  const materialized = await readFile(dotenv, "utf8");

  // A reference is added after the compatibility file was written.
  await writeLayer(project, {
    global: { PLAIN: "plain", API_TOKEN: { ref: REFERENCE } },
  });

  const meta = await resolveEnvMeta({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    composeFile: resolve(project.projectDir, "docker-compose.yml"),
    projectName: "env-ref",
  });
  expect(meta.contractParseError).toBeNull();
  expect(meta.vars.find((entry) => entry.key === "API_TOKEN")).toMatchObject({
    source: "keychain",
  });
  expect(JSON.stringify(meta)).not.toContain(VAULT_WORD);

  const inspected = await inspectProjectEnvMaterialization(target(project));
  expect(inspected.status).toBe("warn");
  expect(inspected.message).toContain("changed since materialization");
  expect(inspected.message).not.toContain(VAULT_WORD);

  // The file itself is still exactly what materialize writes without the
  // reference, so it holds nothing of the user's own.
  expect(
    await classifyMaterializedDotenv({
      projectRoot: project.projectRoot,
      projectDir: project.projectDir,
      serviceNames: SERVICES,
    })
  ).toBe("current");
  expect(await readFile(dotenv, "utf8")).toBe(materialized);
  expect(await keyExists(project)).toBe(false);
});

test(
  "list and explain show a reference without resolving it or starting a provider",
  async () => {
    const project = await createProject({
      global: { PLAIN: "plain", API_TOKEN: { ref: REFERENCE } },
    });

    const listed = await runHack(project, ["env", "list", "--json"]);
    expect(listed.exitCode).toBe(0);
    expect(listed.stdout).not.toContain(VAULT_WORD);
    const payload = JSON.parse(listed.stdout) as {
      vars?: {
        key: string;
        external?: { provider: string };
        storage?: { trust_model: string };
      }[];
    };
    const row = payload.vars?.find((entry) => entry.key === "API_TOKEN");
    expect(row?.external).toEqual({ provider: "op" });
    expect(row?.storage?.trust_model).toBe("external_secret_reference");
    expect(row).not.toHaveProperty("value");
    expect(
      payload.vars?.find((entry) => entry.key === "PLAIN")
    ).not.toHaveProperty("external");

    const shown = await runHackInTerminal(project, [
      "env",
      "list",
      "--show-values",
      "--json",
    ]);
    expect(shown).not.toContain(VAULT_WORD);
    const shownPayload = JSON.parse(shown) as {
      vars?: { key: string; value?: string }[];
    };
    expect(
      shownPayload.vars?.find((entry) => entry.key === "PLAIN")?.value
    ).toBe("plain");
    const shownRow = shownPayload.vars?.find(
      (entry) => entry.key === "API_TOKEN"
    );
    expect(shownRow).toBeDefined();
    expect(shownRow).not.toHaveProperty("value");

    const human = await runHackInTerminal(project, [
      "env",
      "list",
      "--show-values",
    ]);
    expect(human).toContain("<external:op>");
    expect(human).toContain("plain");
    expect(human).not.toContain(VAULT_WORD);

    const explained = await runHack(project, [
      "env",
      "explain",
      "API_TOKEN",
      "--json",
    ]);
    expect(explained.exitCode).toBe(0);
    expect(JSON.parse(explained.stdout)).toMatchObject({
      key: "API_TOKEN",
      available: true,
      secret: true,
      kind: "external",
      external: { provider: "op", ref: REFERENCE },
    });
    const plain = await runHack(project, ["env", "explain", "PLAIN", "--json"]);
    const plainPayload = JSON.parse(plain.stdout) as Record<string, unknown>;
    expect(plainPayload.kind).toBe("plain");
    expect(plainPayload).not.toHaveProperty("external");

    expect(await providerStarted(project)).toBe(false);
    expect(await keyExists(project)).toBe(false);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "env exec runs no command when its reference cannot be supplied",
  async () => {
    const project = await createProject({
      global: { PLAIN: "plain", API_TOKEN: { ref: REFERENCE } },
    });
    const ran = resolve(project.root, "command-ran");

    // `env get` and `env exec` resolve references;
    // tests/env-external-ref-cli.test.ts covers the working cases. Here the
    // fake provider always fails. A plain value next to a reference still
    // reads directly, with no provider.
    const plain = await runHack(project, ["env", "get", "PLAIN"]);
    expect(plain).toMatchObject({ exitCode: 0, stdout: "plain" });
    expect(await providerStarted(project)).toBe(false);

    const executed = await runHack(project, [
      "env",
      "exec",
      "--",
      "sh",
      "-c",
      `echo ran > "${ran}"`,
    ]);
    expect(executed.exitCode).not.toBe(0);
    const output = `${executed.stdout}${executed.stderr}`;
    expect(output).toContain("E_ENV_SOURCE_UNAVAILABLE");
    expect(output).toContain("API_TOKEN");
    expect(output).not.toContain(VAULT_WORD);
    expect(await Bun.file(ran).exists()).toBe(false);

    // The provider was asked, failed, and the command was never started.
    expect(await providerStarted(project)).toBe(true);
    expect(await keyExists(project)).toBe(false);
  },
  CLI_TEST_TIMEOUT_MS
);

/** Every file under `directory` with its content, to compare before and after. */
async function tree(directory: string): Promise<Record<string, string>> {
  const out: Record<string, string> = {};
  for (const entry of await readdir(directory, {
    recursive: true,
    withFileTypes: true,
  })) {
    if (entry.isFile()) {
      const path = join(entry.parentPath, entry.name);
      out[relative(directory, path)] = await readFile(path, "base64");
    }
  }
  return out;
}

test(
  "up, restart and run prepare nothing when a reference cannot be supplied",
  async () => {
    const project = await createProject({
      global: { PLAIN: "plain" },
      api: { API_TOKEN: { ref: REFERENCE } },
    });
    // Skip Compose option values so paths and profile names cannot be
    // mistaken for commands. The model probe reports no variables.
    const engineLog = resolve(project.root, "engine-calls.log");
    await writeFile(
      resolve(project.fakeBin, "docker"),
      `#!/bin/sh
if [ "$1" = compose ]; then
  shift
  while [ "$#" -ge 2 ]; do
    case "$1" in
      --project-directory|--profile|-f|--file|-p|--project-name|--env-file) shift 2 ;;
      *) break ;;
    esac
  done
fi
printf '%s\\n' "$1" >> "${engineLog}"
if [ "$1" = config ]; then echo '{}'; fi
`
    );
    await chmod(resolve(project.fakeBin, "docker"), 0o755);
    await writeFile(
      resolve(project.projectDir, "hack.config.json"),
      `${JSON.stringify({
        name: "env-ref",
        dev_host: "env-ref.hack",
        internal: { dns: false, tls: false },
        logs: { follow_backend: "compose", snapshot_backend: "compose" },
      })}\n`
    );

    // A git repository: `up` adds Hack's entries to `.git/info/exclude`
    // while it prepares, which is the earliest thing it writes. The provider
    // is asked, and fails, before that.
    const init = await runFixtureGit({
      args: ["init", "--quiet", "-b", "main"],
      cwd: project.projectRoot,
    });
    expect(init.exitCode).toBe(0);
    const before = await tree(project.projectRoot);

    for (const args of [
      ["up", "--detach", "--json"],
      ["restart", "--json"],
      ["run", "api", "true"],
    ]) {
      const result = await runHack(project, args);
      const output = `${result.stdout}${result.stderr}`;
      expect(result.exitCode).not.toBe(0);
      expect(output).toContain("E_ENV_SOURCE_UNAVAILABLE");
      expect(output).toContain("API_TOKEN");
      expect(output).not.toContain(VAULT_WORD);
      expect(await tree(project.projectRoot)).toEqual(before);
    }

    // Only read-only model probes are expected before the provider fails.
    const commands = (await Bun.file(engineLog).exists())
      ? (await readFile(engineLog, "utf8")).trimEnd().split("\n")
      : [];
    for (const command of commands) {
      expect(command).toBe("config");
    }
    expect(await providerStarted(project)).toBe(true);
    expect(await keyExists(project)).toBe(false);
  },
  CLI_TEST_TIMEOUT_MS * 2
);
