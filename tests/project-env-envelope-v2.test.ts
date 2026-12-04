/**
 * Env encryption envelope v2 and layer format 2 (HACK-2878, slice 1).
 *
 * Every key, value and layer id here is synthetic and created in this file.
 */
import { afterEach, expect, test } from "bun:test";
import { createCipheriv, createHash, randomBytes } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { YAML } from "bun";
import {
  PROJECT_COMPOSE_FILENAME,
  PROJECT_CONFIG_FILENAME,
  PROJECT_ENV_KEY_FILENAME,
} from "../src/constants.ts";
import {
  ensureProjectEnvSecretKey,
  hydrateProjectEnvLocalLayer,
  inspectProjectEnvLayerKeys,
  parseProjectEnvConfigText,
  protectProjectEnvEntries,
  resolveProjectEnvConfig,
  resolveProjectEnvConfigPath,
  resolveProjectEnvLocalConfigPath,
  resolveProjectEnvValue,
  setProjectEnvValue,
  unsetProjectEnvValue,
} from "../src/lib/project-env-config.ts";
import {
  decryptProjectEnvValueV2,
  encryptProjectEnvValueV2,
  generateProjectEnvLayerId,
  generateProjectEnvV2KeyText,
  isProjectEnvLayerId,
  PROJECT_ENV_V2_KEY_PREFIX,
  ProjectEnvKeyFormatError,
  type ProjectEnvValueContext,
  ProjectEnvValueTextError,
  projectEnvKeyFormat,
} from "../src/lib/project-env-envelope.ts";
import { runFixtureGit } from "./helpers/fixture-git.ts";

const LIMIT = 1024 * 1024;
const INVALID = "Invalid secure env value.";
const FIRST_VALUE = "synthetic-first-7c1d";
const OTHER = "synthetic-other-4e9a";

// --- Known answers -------------------------------------------------------
// Fixed inputs; the expected strings were produced by the WebCrypto
// implementation below, which is written from the spec and shares no code
// with src/lib/project-env-envelope.ts.

const KAT_MASTER: Uint8Array<ArrayBuffer> = Uint8Array.from(
  { length: 32 },
  (_, index) => index
);
const KAT_SALT = Uint8Array.from({ length: 32 }, (_, index) => 32 + index);
const KAT_LAYER_ID_BYTES = Uint8Array.from(
  { length: 16 },
  (_, index) => 0xa0 + index
);
// The test key is the bytes 0 to 31; it protects nothing.
const KAT_KEY = `${PROJECT_ENV_V2_KEY_PREFIX}${Buffer.from(KAT_MASTER).toString("base64url")}`;
const KAT_LAYER_ID = "oKGio6SlpqeoqaqrrK2urw";
const KAT = [
  {
    layer: "staging.local",
    scope: "api",
    name: "DATABASE_URL",
    plaintext: "postgres://app:synthetic@db/app",
    expected:
      "v2:ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8=:vVCDDebDuZUi5wntGosDsQ==:AOH+i93RrWriL1x9Yjaxx83Iy9CxJr5Q3DQ/IFjQrQ==",
  },
  {
    layer: "default",
    scope: "global",
    name: "EMPTY",
    plaintext: "",
    expected:
      "v2:ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8=:cWPM05z1/VMTM+cCd2XdyQ==:",
  },
  {
    layer: "default",
    scope: "global",
    name: "UNICODE",
    plaintext: "naïve ☃ value",
    expected:
      "v2:ICEiIyQlJicoKSorLC0uLzAxMjM0NTY3ODk6Ozw9Pj8=:zyMp6jdpmQceHV66gSy1nQ==:QVJ5tBvvW1QOSUOp5ETviw==",
  },
] as const;

function lengthPrefixed(
  fields: readonly Uint8Array[]
): Uint8Array<ArrayBuffer> {
  const out: number[] = [];
  for (const field of fields) {
    out.push(
      Math.floor(field.length / 2 ** 24) % 256,
      Math.floor(field.length / 2 ** 16) % 256,
      Math.floor(field.length / 2 ** 8) % 256,
      field.length % 256,
      ...field
    );
  }
  return Uint8Array.from(out);
}

/** HKDF-SHA-512 then AES-256-GCM through WebCrypto, from the spec alone. */
async function independentSeal(opts: {
  readonly layer: string;
  readonly scope: string;
  readonly name: string;
  readonly plaintext: string;
}): Promise<string> {
  const text = new TextEncoder();
  const info = lengthPrefixed([
    text.encode("hack.env.value.v2"),
    KAT_LAYER_ID_BYTES,
    text.encode(opts.layer),
    text.encode(opts.scope),
    text.encode(opts.name),
  ]);
  const ikm = await crypto.subtle.importKey("raw", KAT_MASTER, "HKDF", false, [
    "deriveBits",
  ]);
  const okm = new Uint8Array(
    await crypto.subtle.deriveBits(
      { name: "HKDF", hash: "SHA-512", salt: KAT_SALT, info },
      ikm,
      44 * 8
    )
  );
  const key = await crypto.subtle.importKey(
    "raw",
    okm.slice(0, 32),
    "AES-GCM",
    false,
    ["encrypt"]
  );
  const sealed = new Uint8Array(
    await crypto.subtle.encrypt(
      {
        name: "AES-GCM",
        iv: okm.slice(32),
        additionalData: info,
        tagLength: 128,
      },
      key,
      text.encode(opts.plaintext)
    )
  );
  const base64 = (bytes: Uint8Array) => Buffer.from(bytes).toString("base64");
  return `v2:${base64(KAT_SALT)}:${base64(sealed.slice(-16))}:${base64(sealed.slice(0, -16))}`;
}

test("known answers: the module and an independent WebCrypto implementation agree with the fixed vectors", async () => {
  expect(KAT_LAYER_ID).toBe(
    Buffer.from(KAT_LAYER_ID_BYTES).toString("base64url")
  );
  for (const vector of KAT) {
    const context = { layerId: KAT_LAYER_ID, ...vector };
    expect(await independentSeal(vector)).toBe(vector.expected);
    expect(
      encryptProjectEnvValueV2({
        plaintext: vector.plaintext,
        keyText: KAT_KEY,
        context,
        salt: Buffer.from(KAT_SALT),
      })
    ).toBe(vector.expected);
    expect(
      decryptProjectEnvValueV2({
        ciphertext: vector.expected,
        keyText: KAT_KEY,
        context,
        maxCiphertextBytes: LIMIT,
      })
    ).toBe(vector.plaintext);
  }
});

// --- Envelope ------------------------------------------------------------

function context(
  patch: Partial<ProjectEnvValueContext> = {}
): ProjectEnvValueContext {
  return {
    layerId: KAT_LAYER_ID,
    layer: "default",
    scope: "api",
    name: "API_TOKEN",
    ...patch,
  };
}

function opens(
  ciphertext: string,
  keyText: string,
  where: ProjectEnvValueContext
): string | null {
  try {
    return decryptProjectEnvValueV2({
      ciphertext,
      keyText,
      context: where,
      maxCiphertextBytes: LIMIT,
    });
  } catch (error) {
    expect(error).toBeInstanceOf(Error);
    expect((error as Error).message).toBe(INVALID);
    return null;
  }
}

test("each context field alone changes the ciphertext's home: any other place fails to open", () => {
  const keyText = generateProjectEnvV2KeyText();
  const sealed = encryptProjectEnvValueV2({
    plaintext: FIRST_VALUE,
    keyText,
    context: context(),
  });
  expect(opens(sealed, keyText, context())).toBe(FIRST_VALUE);
  for (const elsewhere of [
    context({ layerId: generateProjectEnvLayerId() }),
    context({ layer: "staging" }),
    context({ layer: "default.local" }),
    context({ scope: "global" }),
    context({ name: "API_TOKEN_2" }),
    // Field boundaries are length-prefixed: shifting bytes across one fails.
    context({ scope: "ap", name: "iAPI_TOKEN" }),
  ]) {
    expect(opens(sealed, keyText, elsewhere)).toBeNull();
  }
  expect(opens(sealed, generateProjectEnvV2KeyText(), context())).toBeNull();
});

test("values round-trip exactly, including a leading byte-order mark and an empty string", () => {
  const keyText = generateProjectEnvV2KeyText();
  for (const plaintext of [
    "",
    "﻿token",
    "﻿",
    "line one\nline two\n",
    "  padded  ",
    "naïve ☃ 🔑",
  ]) {
    const sealed = encryptProjectEnvValueV2({
      plaintext,
      keyText,
      context: context(),
    });
    const opened = opens(sealed, keyText, context());
    expect(opened).toBe(plaintext);
    expect(opened?.length).toBe(plaintext.length);
  }
});

test("a value with an unpaired surrogate is refused instead of being stored changed", () => {
  const keyText = generateProjectEnvV2KeyText();
  for (const illFormed of ["\ud800token", "token\udc00", "a\ud800b"]) {
    let caught: unknown;
    try {
      encryptProjectEnvValueV2({
        plaintext: illFormed,
        keyText,
        context: context(),
      });
    } catch (error) {
      caught = error;
    }
    expect(caught).toBeInstanceOf(ProjectEnvValueTextError);
    expect(String(caught)).not.toContain("token");
  }
  // A well-formed pair is fine.
  const pair = "🔑";
  expect(
    opens(
      encryptProjectEnvValueV2({
        plaintext: pair,
        keyText,
        context: context(),
      }),
      keyText,
      context()
    )
  ).toBe(pair);
});

test("every encryption draws a fresh salt, so equal inputs give different ciphertext", () => {
  const keyText = generateProjectEnvV2KeyText();
  const salts = new Set<string>();
  for (let index = 0; index < 64; index++) {
    const sealed = encryptProjectEnvValueV2({
      plaintext: FIRST_VALUE,
      keyText,
      context: context(),
    });
    const [, salt] = sealed.split(":");
    expect(Buffer.from(salt ?? "", "base64")).toHaveLength(32);
    salts.add(salt ?? "");
  }
  expect(salts.size).toBe(64);
});

test("malformed, truncated, tampered and oversized v2 values share one value-free error", () => {
  const keyText = generateProjectEnvV2KeyText();
  const sealed = encryptProjectEnvValueV2({
    plaintext: FIRST_VALUE,
    keyText,
    context: context(),
  });
  const [prefix = "", salt = "", tag = "", body = ""] = sealed.split(":");
  const flip = (text: string) => {
    const bytes = Buffer.from(text, "base64");
    bytes[0] = (bytes[0] ?? 0) ^ 1;
    return bytes.toString("base64");
  };
  for (const broken of [
    "",
    "v2",
    `${prefix}:${salt}:${tag}`,
    `${prefix}:${salt}:${tag}:${body}:extra`,
    `v1:${salt}:${tag}:${body}`,
    `v3:${salt}:${tag}:${body}`,
    `${prefix}:${flip(salt)}:${tag}:${body}`,
    `${prefix}:${salt}:${flip(tag)}:${body}`,
    `${prefix}:${salt}:${tag}:${flip(body)}`,
    `${prefix}:${salt.slice(0, -4)}:${tag}:${body}`,
    `${prefix}:${salt}:${tag.slice(0, -4)}:${body}`,
    // Not canonical base64: padding dropped, and URL-safe alphabet.
    `${prefix}:${salt.replace(/=+$/, "")}:${tag}:${body}`,
    `${prefix}:${salt}:${tag}:${body.replaceAll("+", "-").replaceAll("/", "_")}x`,
  ]) {
    expect(opens(broken, keyText, context())).toBeNull();
  }
  expect(() =>
    decryptProjectEnvValueV2({
      ciphertext: sealed,
      keyText,
      context: context(),
      maxCiphertextBytes: 4,
    })
  ).toThrow(INVALID);
});

// --- Key formats ---------------------------------------------------------

test("key text is classified by format, and a malformed v2 key is refused without showing it", () => {
  const generated = generateProjectEnvV2KeyText();
  expect(generated.startsWith(PROJECT_ENV_V2_KEY_PREFIX)).toBe(true);
  expect(generated).toHaveLength(PROJECT_ENV_V2_KEY_PREFIX.length + 43);
  expect(projectEnvKeyFormat(generated)).toBe("v2");
  expect(projectEnvKeyFormat(randomBytes(32).toString("base64url"))).toBe(
    "legacy"
  );
  for (const typed of [
    "correct horse battery staple",
    randomBytes(32).toString("base64"),
    randomBytes(31).toString("base64url"),
    // 43 characters, but the last one carries stray bits: not canonical.
    `${"A".repeat(42)}B`,
  ]) {
    expect(projectEnvKeyFormat(typed)).toBe("legacy-typed");
  }
  for (const malformed of [
    PROJECT_ENV_V2_KEY_PREFIX,
    `${PROJECT_ENV_V2_KEY_PREFIX}short`,
    `${PROJECT_ENV_V2_KEY_PREFIX}${"A".repeat(42)}B`,
    `${generated}=`,
  ]) {
    let caught: unknown;
    try {
      projectEnvKeyFormat(malformed);
    } catch (error) {
      caught = error;
    }
    expect(caught).toBeInstanceOf(ProjectEnvKeyFormatError);
    expect(String(caught)).not.toContain(
      malformed.slice(PROJECT_ENV_V2_KEY_PREFIX.length) || "\u0000"
    );
  }
  expect(isProjectEnvLayerId(generateProjectEnvLayerId())).toBe(true);
  for (const bad of ["", "short", `${"A".repeat(21)}B`, 7, null]) {
    expect(isProjectEnvLayerId(bad)).toBe(false);
  }
});

// --- Projects ------------------------------------------------------------

type Project = {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly keyFile: string;
};

const roots = new Set<string>();
afterEach(async () => {
  for (const root of roots) {
    await rm(root, { recursive: true, force: true });
  }
  roots.clear();
  Reflect.deleteProperty(process.env, "HACK_ENV_SECRET_KEY");
});

async function createProject(keyText?: string): Promise<Project> {
  const root = await mkdtemp(join(tmpdir(), "hack-env-v2-"));
  roots.add(root);
  const projectRoot = resolve(root, "repo");
  const projectDir = resolve(projectRoot, ".hack");
  await mkdir(projectDir, { recursive: true });
  await writeFile(
    resolve(projectDir, PROJECT_COMPOSE_FILENAME),
    "services:\n  api:\n    image: alpine:3.20\n  web:\n    image: alpine:3.20\n"
  );
  await writeFile(
    resolve(projectDir, PROJECT_CONFIG_FILENAME),
    `${JSON.stringify({ name: "env-v2", dev_host: "env-v2.hack" }, null, 2)}\n`
  );
  await writeFile(
    resolve(projectRoot, ".gitignore"),
    `${PROJECT_ENV_KEY_FILENAME}\n`
  );
  const keyFile = resolve(projectRoot, PROJECT_ENV_KEY_FILENAME);
  if (keyText !== undefined) {
    await writeFile(keyFile, `${keyText}\n`, { mode: 0o600 });
  }
  return { projectRoot, projectDir, keyFile };
}

type LayerDocument = {
  version: number;
  environment: string;
  secretsprovider: string;
  id?: string;
  values: Record<string, Record<string, unknown>>;
};

async function readLayer(path: string): Promise<LayerDocument> {
  return YAML.parse(await readFile(path, "utf8")) as LayerDocument;
}

function secure(document: LayerDocument, scope: string, name: string): string {
  const value = document.values[scope]?.[name];
  if (typeof value !== "object" || value === null || !("secure" in value)) {
    throw new Error(`expected a secure value at ${scope}.${name}`);
  }
  return String(value.secure);
}

async function setSecret(
  project: Project,
  opts: {
    readonly key: string;
    readonly value: string;
    readonly scope?: string;
    readonly envName?: string | null;
    readonly local?: boolean;
    readonly secret?: boolean;
  }
) {
  return await setProjectEnvValue({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: opts.envName ?? null,
    local: opts.local,
    scope: opts.scope ?? "global",
    key: opts.key,
    value: opts.value,
    secret: opts.secret ?? true,
  });
}

async function resolved(project: Project, envName: string | null = null) {
  const config = await resolveProjectEnvConfig({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName,
    serviceNames: ["api", "web"],
  });
  if (config === null) {
    throw new Error("expected an env config");
  }
  return config;
}

function basePath(project: Project, envName: string | null = null): string {
  return resolveProjectEnvConfigPath({
    projectDir: project.projectDir,
    envName,
  });
}

test("the first secret of a project creates a v2 key and turns its layer into format 2", async () => {
  const project = await createProject();
  // A plain value first: no key, and the layer stays format 1.
  await setSecret(project, { key: "PLAIN", value: "visible", secret: false });
  expect(await Bun.file(project.keyFile).exists()).toBe(false);
  const before = await readLayer(basePath(project));
  expect(before.version).toBe(1);
  expect(before.id).toBeUndefined();

  const result = await setSecret(project, {
    key: "API_TOKEN",
    value: FIRST_VALUE,
  });
  expect(result.createdKey).toBe(true);
  const keyText = (await readFile(project.keyFile, "utf8")).trim();
  expect(projectEnvKeyFormat(keyText)).toBe("v2");

  const layer = await readLayer(basePath(project));
  expect(layer.version).toBe(2);
  expect(isProjectEnvLayerId(layer.id)).toBe(true);
  expect(layer.values.global?.PLAIN).toBe("visible");
  expect(secure(layer, "global", "API_TOKEN").startsWith("v2:")).toBe(true);
  expect(JSON.stringify(layer)).not.toContain(FIRST_VALUE);

  const config = await resolved(project);
  expect(config.globalEnv).toEqual({
    PLAIN: "visible",
    API_TOKEN: FIRST_VALUE,
  });
  expect(
    await resolveProjectEnvValue({
      projectRoot: project.projectRoot,
      projectDir: project.projectDir,
      envName: null,
      scope: "global",
      key: "API_TOKEN",
      serviceNames: ["api", "web"],
    })
  ).toEqual({ value: FIRST_VALUE });

  // Another layer with plain values only stays format 1 under the v2 key.
  await setSecret(project, {
    key: "STAGING_PLAIN",
    value: "visible",
    secret: false,
    envName: "staging",
  });
  const staging = await readLayer(basePath(project, "staging"));
  expect(staging.version).toBe(1);
  expect(staging.id).toBeUndefined();
});

test("every writer keeps a format-2 layer's version and id, including after its last secret is removed", async () => {
  const project = await createProject();
  await setSecret(project, {
    key: "API_TOKEN",
    value: FIRST_VALUE,
    scope: "api",
  });
  const path = basePath(project);
  const { id } = await readLayer(path);
  expect(isProjectEnvLayerId(id)).toBe(true);
  const header = async () => {
    const layer = await readLayer(path);
    return { version: layer.version, id: layer.id };
  };

  await setSecret(project, { key: "PLAIN", value: "one", secret: false });
  expect(await header()).toEqual({ version: 2, id });
  await setSecret(project, { key: "SECOND", value: OTHER });
  expect(await header()).toEqual({ version: 2, id });
  await unsetProjectEnvValue({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: null,
    scope: "global",
    key: "PLAIN",
  });
  expect(await header()).toEqual({ version: 2, id });
  await setSecret(project, {
    key: "TO_PROTECT",
    value: "later",
    secret: false,
  });
  const protectedEntries = await protectProjectEnvEntries({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: null,
    targets: [{ key: "TO_PROTECT" }],
  });
  expect(protectedEntries.map((entry) => entry.key)).toEqual(["TO_PROTECT"]);
  expect(await header()).toEqual({ version: 2, id });
  expect(
    secure(await readLayer(path), "global", "TO_PROTECT").startsWith("v2:")
  ).toBe(true);

  for (const [scope, key] of [
    ["api", "API_TOKEN"],
    ["global", "SECOND"],
    ["global", "TO_PROTECT"],
  ] as const) {
    await unsetProjectEnvValue({
      projectRoot: project.projectRoot,
      projectDir: project.projectDir,
      envName: null,
      scope,
      key,
    });
  }
  const emptied = await readLayer(path);
  expect(JSON.stringify(emptied.values)).not.toContain("secure");
  expect({ version: emptied.version, id: emptied.id }).toEqual({
    version: 2,
    id,
  });
});

test("setting the same value keeps its v2 ciphertext; a changed value gets a new salt", async () => {
  const project = await createProject();
  await setSecret(project, { key: "API_TOKEN", value: FIRST_VALUE });
  const path = basePath(project);
  const first = secure(await readLayer(path), "global", "API_TOKEN");
  const bytes = await readFile(path);

  const repeat = await setSecret(project, {
    key: "API_TOKEN",
    value: FIRST_VALUE,
  });
  expect(repeat.changed).toBe(false);
  expect((await readFile(path)).equals(bytes)).toBe(true);

  await setSecret(project, { key: "API_TOKEN", value: OTHER });
  const second = secure(await readLayer(path), "global", "API_TOKEN");
  expect(second).not.toBe(first);
  expect(second.split(":")[1]).not.toBe(first.split(":")[1]);
  expect((await resolved(project)).globalEnv.API_TOKEN).toBe(OTHER);
});

test("a v2 value moved to another variable, scope, overlay or layer file does not open", async () => {
  const project = await createProject();
  await setSecret(project, {
    key: "API_TOKEN",
    value: FIRST_VALUE,
    scope: "api",
  });
  await setSecret(project, {
    key: "STAGING_TOKEN",
    value: OTHER,
    envName: "staging",
  });
  const path = basePath(project);
  const original = await readFile(path, "utf8");
  const layer = await readLayer(path);
  const sealed = secure(layer, "api", "API_TOKEN");
  expect((await resolved(project)).serviceEnv.api?.API_TOKEN).toBe(FIRST_VALUE);

  const plant = async (target: string, document: LayerDocument) => {
    await writeFile(target, YAML.stringify(document, null, 2));
  };
  const refuses = async (envName: string | null = null) => {
    let message = "";
    try {
      await resolved(project, envName);
    } catch (error) {
      message = (error as Error).message;
    }
    expect(message).toBe(INVALID);
    expect(message).not.toContain(FIRST_VALUE);
  };

  // Another variable in the same scope.
  await plant(path, {
    ...layer,
    values: { ...layer.values, api: { RENAMED: { secure: sealed } } },
  });
  await refuses();
  // Another scope.
  await plant(path, {
    ...layer,
    values: { global: { API_TOKEN: { secure: sealed } } },
  });
  await refuses();
  // The same place in another layer of the same project (its own id).
  await writeFile(path, original);
  const stagingPath = basePath(project, "staging");
  const staging = await readLayer(stagingPath);
  await plant(stagingPath, {
    ...staging,
    values: { ...staging.values, api: { API_TOKEN: { secure: sealed } } },
  });
  await refuses("staging");
  // The whole base file copied over another overlay, id and all.
  await writeFile(stagingPath, original);
  await refuses("staging");
  // A changed or missing id.
  await plant(path, { ...layer, id: generateProjectEnvLayerId() });
  await refuses();

  await writeFile(path, original);
  expect((await resolved(project)).serviceEnv.api?.API_TOKEN).toBe(FIRST_VALUE);
});

test("format 2 needs a valid id, and the file's own environment text is not what binds a value", async () => {
  const project = await createProject();
  await setSecret(project, { key: "API_TOKEN", value: FIRST_VALUE });
  const path = basePath(project);
  const layer = await readLayer(path);
  for (const broken of [
    { ...layer, id: undefined },
    { ...layer, id: "short" },
    { ...layer, id: 7 },
    { ...layer, version: 3 },
  ]) {
    const read = parseProjectEnvConfigText({
      path,
      environment: "default",
      text: YAML.stringify(broken, null, 2),
    });
    expect(read.parseError).toBeDefined();
    expect(read.parseError).not.toContain(String(layer.id));
  }
  // Editing the `environment` text changes nothing: the layer file's name is
  // what a value is bound to.
  await writeFile(
    path,
    YAML.stringify({ ...layer, environment: "staging" }, null, 2)
  );
  expect((await resolved(project)).globalEnv.API_TOKEN).toBe(FIRST_VALUE);
});

// --- Generations ---------------------------------------------------------

function sealV1(keyText: string, plaintext: string): string {
  const iv = randomBytes(12);
  const cipher = createCipheriv(
    "aes-256-gcm",
    createHash("sha256").update(keyText, "utf8").digest(),
    iv,
    { authTagLength: 16 }
  );
  const body = Buffer.concat([
    cipher.update(plaintext, "utf8"),
    cipher.final(),
  ]);
  return `v1:${iv.toString("base64")}:${cipher.getAuthTag().toString("base64")}:${body.toString("base64")}`;
}

test("a project on a legacy key is unchanged: v1 values, format-1 layers, the same key", async () => {
  const legacyKey = randomBytes(32).toString("base64url");
  const project = await createProject(legacyKey);
  const result = await setSecret(project, {
    key: "API_TOKEN",
    value: FIRST_VALUE,
  });
  expect(result.createdKey).toBe(false);
  expect((await readFile(project.keyFile, "utf8")).trim()).toBe(legacyKey);
  const layer = await readLayer(basePath(project));
  expect(layer.version).toBe(1);
  expect(layer.id).toBeUndefined();
  expect(secure(layer, "global", "API_TOKEN").startsWith("v1:")).toBe(true);
  expect((await resolved(project)).globalEnv.API_TOKEN).toBe(FIRST_VALUE);

  // A hand-sealed v1 value under the same legacy key still opens.
  layer.values.global = {
    ...layer.values.global,
    PLANTED: { secure: sealV1(legacyKey, OTHER) },
  };
  await writeFile(basePath(project), YAML.stringify(layer, null, 2));
  expect((await resolved(project)).globalEnv.PLANTED).toBe(OTHER);
});

test("the generations do not mix: a v2 key refuses v1 values and a legacy key refuses v2 values", async () => {
  const v2Key = generateProjectEnvV2KeyText();
  const v2Project = await createProject(v2Key);
  await setSecret(v2Project, { key: "API_TOKEN", value: FIRST_VALUE });
  const path = basePath(v2Project);
  const layer = await readLayer(path);
  const v2Value = secure(layer, "global", "API_TOKEN");
  const raw = v2Key.slice(PROJECT_ENV_V2_KEY_PREFIX.length);

  // A valid v1 value sealed with the same key text, or with its 43 raw
  // characters, is not accepted under the v2 key.
  for (const planted of [sealV1(v2Key, OTHER), sealV1(raw, OTHER)]) {
    await writeFile(
      path,
      YAML.stringify(
        {
          ...layer,
          values: { global: { API_TOKEN: { secure: planted } } },
        },
        null,
        2
      )
    );
    await expect(resolved(v2Project)).rejects.toThrow(INVALID);
  }
  // Relabelling a v2 value as v1 does not open either.
  await writeFile(
    path,
    YAML.stringify(
      {
        ...layer,
        values: {
          global: { API_TOKEN: { secure: v2Value.replace(/^v2:/, "v1:") } },
        },
      },
      null,
      2
    )
  );
  await expect(resolved(v2Project)).rejects.toThrow(INVALID);
  // Writing a secret into a layer whose other secret does not open is refused.
  await expect(
    setSecret(v2Project, { key: "SECOND", value: FIRST_VALUE })
  ).rejects.toThrow("Refusing to store a secret");

  // The same v2 layer under a legacy key (the 43 raw characters): refused.
  await writeFile(path, YAML.stringify(layer, null, 2));
  await writeFile(v2Project.keyFile, `${raw}\n`, { mode: 0o600 });
  await expect(resolved(v2Project)).rejects.toThrow(INVALID);
  await writeFile(v2Project.keyFile, `${v2Key}\n`, { mode: 0o600 });
  expect((await resolved(v2Project)).globalEnv.API_TOKEN).toBe(FIRST_VALUE);
});

test("a format-1 layer that already holds v1 secrets is not upgraded in place under a v2 key", async () => {
  const legacyKey = randomBytes(32).toString("base64url");
  const project = await createProject(legacyKey);
  await setSecret(project, { key: "API_TOKEN", value: FIRST_VALUE });
  const bytes = await readFile(basePath(project));
  // The key is replaced by a v2 key without converting the layer.
  await writeFile(project.keyFile, `${generateProjectEnvV2KeyText()}\n`, {
    mode: 0o600,
  });
  await expect(resolved(project)).rejects.toThrow(INVALID);
  await expect(
    setSecret(project, { key: "SECOND", value: OTHER })
  ).rejects.toThrow("Refusing to store a secret");
  expect((await readFile(basePath(project))).equals(bytes)).toBe(true);
});

// --- Other writers and readers -------------------------------------------

test("hydration under a v2 key writes v2 values bound to the local layer", async () => {
  const project = await createProject();
  const result = await hydrateProjectEnvLocalLayer({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: null,
    scope: "api",
    entries: new Map([["DB_PASS", FIRST_VALUE]]),
    secret: true,
  });
  expect(result.createdKey).toBe(true);
  const localPath = resolveProjectEnvLocalConfigPath({
    projectDir: project.projectDir,
    envName: null,
  });
  expect(result.filePath).toBe(localPath);
  const layer = await readLayer(localPath);
  expect(layer.version).toBe(2);
  expect(isProjectEnvLayerId(layer.id)).toBe(true);
  const sealed = secure(layer, "api", "DB_PASS");
  expect(sealed.startsWith("v2:")).toBe(true);
  expect((await resolved(project)).serviceEnv.api?.DB_PASS).toBe(FIRST_VALUE);

  // Hydrating the same value again leaves the bytes alone.
  const bytes = await readFile(localPath);
  const repeat = await hydrateProjectEnvLocalLayer({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: null,
    scope: "api",
    entries: new Map([["DB_PASS", FIRST_VALUE]]),
    secret: true,
  });
  expect(repeat.changed).toBe(false);
  expect((await readFile(localPath)).equals(bytes)).toBe(true);

  // The local value does not open when copied into the shared layer.
  await setSecret(project, { key: "SHARED", value: OTHER });
  const shared = await readLayer(basePath(project));
  shared.values.api = { DB_PASS: { secure: sealed } };
  await rm(localPath);
  await writeFile(basePath(project), YAML.stringify(shared, null, 2));
  await expect(resolved(project)).rejects.toThrow(INVALID);
});

test("the layer key report counts v2 values that open, and names the ones that do not", async () => {
  const project = await createProject();
  await setSecret(project, {
    key: "API_TOKEN",
    value: FIRST_VALUE,
    scope: "api",
  });
  await setSecret(project, { key: "SECOND", value: OTHER });
  const path = basePath(project);
  const report = async () =>
    (
      await inspectProjectEnvLayerKeys({
        projectRoot: project.projectRoot,
        projectDir: project.projectDir,
      })
    ).reports.find((layer) => layer.path === path);
  expect(await report()).toMatchObject({
    secretCount: 2,
    openCount: 2,
    unopened: [],
  });
  const layer = await readLayer(path);
  layer.values.global = {
    SECOND: { secure: secure(layer, "api", "API_TOKEN") },
  };
  await writeFile(path, YAML.stringify(layer, null, 2));
  const moved = await report();
  expect(moved).toMatchObject({ secretCount: 2, openCount: 1 });
  expect(moved?.unopened).toEqual([{ scope: "global", name: "SECOND" }]);
  expect(JSON.stringify(moved)).not.toContain(FIRST_VALUE);
});

test("the v4 migration can ask for a legacy key; every other first key is v2", async () => {
  const legacy = await createProject();
  const created = await ensureProjectEnvSecretKey({
    projectRoot: legacy.projectRoot,
    newKeyFormat: "legacy",
  });
  expect(created.created).toBe(true);
  expect(projectEnvKeyFormat(created.keyText)).toBe("legacy");
  // An existing key is returned as it is, whatever format was asked for.
  const again = await ensureProjectEnvSecretKey({
    projectRoot: legacy.projectRoot,
  });
  expect(again.created).toBe(false);
  expect(again.keyText).toBe(created.keyText);

  const fresh = await createProject();
  const v2 = await ensureProjectEnvSecretKey({
    projectRoot: fresh.projectRoot,
  });
  expect(projectEnvKeyFormat(v2.keyText)).toBe("v2");
});

// --- Review regressions ---------------------------------------------------

test("the exported v2 functions refuse a key without the exact prefix, and overlong salt or tag text", () => {
  const keyText = generateProjectEnvV2KeyText();
  const sealed = encryptProjectEnvValueV2({
    plaintext: FIRST_VALUE,
    keyText,
    context: context(),
  });
  const payload = keyText.slice(PROJECT_ENV_V2_KEY_PREFIX.length);
  for (const wrongPrefix of [
    `${"x".repeat(PROJECT_ENV_V2_KEY_PREFIX.length)}${payload}`,
    `hack-env-key-v3:${payload}`,
    payload,
  ]) {
    expect(() =>
      encryptProjectEnvValueV2({
        plaintext: FIRST_VALUE,
        keyText: wrongPrefix,
        context: context(),
      })
    ).toThrow(ProjectEnvKeyFormatError);
    expect(() =>
      decryptProjectEnvValueV2({
        ciphertext: sealed,
        keyText: wrongPrefix,
        context: context(),
        maxCiphertextBytes: LIMIT,
      })
    ).toThrow(ProjectEnvKeyFormatError);
  }
  const [prefix = "", salt = "", tag = "", body = ""] = sealed.split(":");
  const long = Buffer.alloc(3 * 1024 * 1024, 1).toString("base64");
  for (const broken of [
    `${prefix}:${long}:${tag}:${body}`,
    `${prefix}:${salt}:${long}:${body}`,
  ]) {
    expect(opens(broken, keyText, context())).toBeNull();
  }
});

test("hack.env.local.yaml is bound to the role it was selected with", async () => {
  // Outside git, this file is the machine-local base layer unless its own
  // text names the overlay `local`. Changing that text must not move its
  // secrets to the other role.
  const project = await createProject();
  // A shared base layer, so both selections below have something to resolve.
  await setSecret(project, { key: "PLAIN", value: "visible", secret: false });
  await hydrateProjectEnvLocalLayer({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: null,
    scope: "global",
    entries: new Map([["DB_PASS", FIRST_VALUE]]),
    secret: true,
  });
  const localPath = resolveProjectEnvLocalConfigPath({
    projectDir: project.projectDir,
    envName: null,
  });
  expect(localPath.endsWith("hack.env.local.yaml")).toBe(true);
  expect((await resolved(project)).globalEnv.DB_PASS).toBe(FIRST_VALUE);
  const original = await readFile(localPath, "utf8");
  const layer = await readLayer(localPath);
  expect(layer.environment).toBe("default");

  await writeFile(
    localPath,
    YAML.stringify({ ...layer, environment: "local" }, null, 2)
  );
  // Now the shared overlay `local`: the value is not delivered to the base
  // selection, and selecting the overlay does not open it.
  expect((await resolved(project)).globalEnv.DB_PASS).toBeUndefined();
  await expect(resolved(project, "local")).rejects.toThrow(INVALID);

  await writeFile(localPath, original);
  expect((await resolved(project)).globalEnv.DB_PASS).toBe(FIRST_VALUE);
});

test("layer format and key format must agree in both directions", async () => {
  const v2Key = generateProjectEnvV2KeyText();
  const project = await createProject(v2Key);
  await setSecret(project, { key: "API_TOKEN", value: FIRST_VALUE });
  await setSecret(project, { key: "PLAIN", value: "visible", secret: false });
  await unsetProjectEnvValue({
    projectRoot: project.projectRoot,
    projectDir: project.projectDir,
    envName: null,
    scope: "global",
    key: "API_TOKEN",
  });
  const path = basePath(project);
  const emptied = await readLayer(path);
  expect(emptied.version).toBe(2);

  // A legacy key cannot write a v1 value into the format-2 layer.
  const legacyKey = randomBytes(32).toString("base64url");
  await writeFile(project.keyFile, `${legacyKey}\n`, { mode: 0o600 });
  const bytes = await readFile(path);
  let message = "";
  try {
    await setSecret(project, { key: "SECOND", value: OTHER });
  } catch (error) {
    message = (error as Error).message;
  }
  expect(message).toContain("this env layer is format 2");
  expect(message).not.toContain(legacyKey);
  expect((await readFile(path)).equals(bytes)).toBe(true);

  // An authentic v1 value planted in the format-2 layer does not open under
  // the legacy key that sealed it.
  emptied.values.global = {
    ...emptied.values.global,
    PLANTED: { secure: sealV1(legacyKey, OTHER) },
  };
  await writeFile(path, YAML.stringify(emptied, null, 2));
  await expect(resolved(project)).rejects.toThrow(INVALID);
});

test("no key is created while a layer already holds ciphertext", async () => {
  const project = await createProject();
  await setSecret(project, {
    key: "STAGING_TOKEN",
    value: FIRST_VALUE,
    envName: "staging",
  });
  const stagingBytes = await readFile(basePath(project, "staging"));
  // The key is lost; the staging layer still holds its ciphertext.
  await rm(project.keyFile);
  let caught: unknown;
  try {
    // Another, empty layer: the target itself gives no reason to refuse.
    await setSecret(project, { key: "API_TOKEN", value: OTHER });
  } catch (error) {
    caught = error;
  }
  expect(caught).toBeInstanceOf(Error);
  expect((caught as { code?: string }).code).toBe("E_ENV_KEY_MISSING");
  expect(await Bun.file(project.keyFile).exists()).toBe(false);
  expect(await Bun.file(basePath(project)).exists()).toBe(false);
  expect(
    (await readFile(basePath(project, "staging"))).equals(stagingBytes)
  ).toBe(true);
  await expect(
    ensureProjectEnvSecretKey({ projectRoot: project.projectRoot })
  ).rejects.toThrow("already has encrypted env values");
});

test("no key is created when a layer cannot be read as a layer, whatever its file name's case", async () => {
  const damagedProject = await createProject();
  // A damaged layer: it may hold ciphertext under a key this checkout lacks.
  await writeFile(
    resolve(damagedProject.projectDir, "hack.env.staging.yaml"),
    "version: 1\nvalues: [not, a, layer\n"
  );
  let message = "";
  try {
    await setSecret(damagedProject, { key: "API_TOKEN", value: FIRST_VALUE });
  } catch (error) {
    message = (error as Error).message;
  }
  expect(message).toContain("Refusing to create a project env key");
  expect(message).toContain("hack.env.staging.yaml");
  expect(await Bun.file(damagedProject.keyFile).exists()).toBe(false);
  expect(await Bun.file(basePath(damagedProject)).exists()).toBe(false);

  // A layer whose name differs only in case still counts.
  const project = await createProject();
  const legacyKey = randomBytes(32).toString("base64url");
  await writeFile(
    resolve(project.projectDir, "HACK.ENV.OTHER.YAML"),
    YAML.stringify(
      {
        version: 1,
        environment: "other",
        secretsprovider: "project_key",
        values: { global: { OLD: { secure: sealV1(legacyKey, OTHER) } } },
      },
      null,
      2
    )
  );
  await expect(
    setSecret(project, { key: "API_TOKEN", value: FIRST_VALUE })
  ).rejects.toThrow("already has encrypted env values");
  expect(await Bun.file(project.keyFile).exists()).toBe(false);
});

test("`--env local` in git, on an untracked hack.env.local.yaml, seals for the local base role readers select", async () => {
  // In git the untracked file stays the machine-local base layer whatever its
  // text says. A write that names it as the overlay `local` must still
  // produce a value that opens there.
  const project = await createProject();
  const init = await runFixtureGit({
    cwd: project.projectRoot,
    args: ["init", "--quiet", "-b", "main"],
  });
  expect(init.exitCode).toBe(0);
  await setSecret(project, { key: "PLAIN", value: "visible", secret: false });
  await setSecret(project, {
    key: "LOCAL_BASE",
    value: FIRST_VALUE,
    local: true,
  });
  const localPath = resolveProjectEnvLocalConfigPath({
    projectDir: project.projectDir,
    envName: null,
  });
  const written = await setSecret(project, {
    key: "NAMED_OVERLAY",
    value: OTHER,
    envName: "local",
  });
  expect(written.filePath).toBe(localPath);
  const config = await resolved(project);
  expect(config.globalEnv.LOCAL_BASE).toBe(FIRST_VALUE);
  expect(config.globalEnv.NAMED_OVERLAY).toBe(OTHER);
});

test("`--env local` outside git makes the file the overlay, and its secret opens as the overlay", async () => {
  // Outside git the write stamps `environment: local`, which is what makes
  // hack.env.local.yaml the shared overlay of that name.
  const project = await createProject();
  await setSecret(project, { key: "PLAIN", value: "visible", secret: false });
  await setSecret(project, {
    key: "NAMED_OVERLAY",
    value: OTHER,
    envName: "local",
  });
  expect((await resolved(project, "local")).globalEnv.NAMED_OVERLAY).toBe(
    OTHER
  );
  expect((await resolved(project)).globalEnv.NAMED_OVERLAY).toBeUndefined();
});

test("a rewrite through `--env local` that would change the file's role is refused while it holds v2 secrets", async () => {
  // Outside git, hack.env.local.yaml is the machine-local base layer here,
  // and any `--env local` write would stamp it as the shared overlay.
  const project = await createProject();
  await setSecret(project, { key: "PLAIN", value: "visible", secret: false });
  await setSecret(project, {
    key: "LOCAL_BASE",
    value: FIRST_VALUE,
    local: true,
  });
  await setSecret(project, {
    key: "LOCAL_PLAIN",
    value: "visible",
    local: true,
    secret: false,
  });
  const localPath = resolveProjectEnvLocalConfigPath({
    projectDir: project.projectDir,
    envName: null,
  });
  const bytes = await readFile(localPath);
  const attempts = [
    () =>
      setSecret(project, {
        key: "ANOTHER",
        value: "visible",
        envName: "local",
        secret: false,
      }),
    () =>
      setSecret(project, { key: "ANOTHER", value: OTHER, envName: "local" }),
    () =>
      unsetProjectEnvValue({
        projectRoot: project.projectRoot,
        projectDir: project.projectDir,
        envName: "local",
        scope: "global",
        key: "LOCAL_PLAIN",
      }),
  ];
  for (const attempt of attempts) {
    let message = "";
    try {
      await attempt();
    } catch (error) {
      message = (error as Error).message;
    }
    expect(message).toContain("Refusing to change");
    expect(message).not.toContain(FIRST_VALUE);
    expect((await readFile(localPath)).equals(bytes)).toBe(true);
  }
  expect((await resolved(project)).globalEnv.LOCAL_BASE).toBe(FIRST_VALUE);
});
