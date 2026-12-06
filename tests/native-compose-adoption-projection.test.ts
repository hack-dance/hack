import { afterEach, beforeEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import {
  resolveModernComposeEnvOverrides,
  resolveRuntimeHostMetadataOverride,
} from "../src/commands/project.ts";
import { PROJECT_ENV_KEY_FILENAME } from "../src/constants.ts";
import {
  renderComposeEnvReferenceOverride,
  renderManagedComposeEnvOverride,
} from "../src/lib/compose-managed-env.ts";
import {
  hasLegacyComposeGeneratedSources,
  LegacyAdoptionInternalOverrideChangedError,
  LegacyComposeAdoptionProjection,
  legacyAdoptionInternalOverridePath,
  readSavedLegacyComposeAdoptionProjection,
  savedLegacyComposeEnvOverrideChanged,
} from "../src/lib/native-compose-adoption-projection.ts";
import {
  compileNativeConfig,
  planNativeConfig,
} from "../src/lib/native-config-compiler.ts";
import { acquireNativeConfigImportInputs } from "../src/lib/native-config-import-inputs.ts";
import {
  defaultProjectSlugFromPath,
  findProjectContextAtRoot,
} from "../src/lib/project.ts";
import {
  resolveProjectEnvConfig,
  setProjectEnvValue,
} from "../src/lib/project-env-config.ts";
import { buildRuntimeHostMetadataOverride } from "../src/lib/runtime-host-metadata.ts";
import { restoreEnv } from "./helpers/env.ts";
import { managedEnvCompilerFixture } from "./helpers/managed-env-compiler.ts";
import {
  mkdirOwnedFixture,
  writeOwnedFixture,
} from "./helpers/owned-fixture.ts";

const CANARY = "synthetic-projection-private-value";
const KEYS = [
  "CI",
  "HACK_EXECUTION_MODE",
  "HACK_ENV_SECRET_KEY",
  "HACK_HOME",
] as const;
/** Synthetic internal override in the shape `hack up` writes. */
const INTERNAL =
  "services:\n  web:\n    dns:\n      - 192.0.2.53\n    extra_hosts:\n      fixture.hack: 192.0.2.80\n  worker:\n    dns:\n      - 192.0.2.53\n";
let root: string;
/** Hack's home for this case, so no read reaches the developer's own. */
let home: string;
let saved: Record<string, string | undefined>;
let compose: string;
beforeEach(async () => {
  saved = Object.fromEntries(KEYS.map((key) => [key, process.env[key]]));
  for (const key of KEYS) {
    Reflect.deleteProperty(process.env, key);
  }
  root = await realpath(await mkdtemp(join(tmpdir(), "adoption-projection-")));
  home = await realpath(
    await mkdtemp(join(tmpdir(), "adoption-projection-home-"))
  );
  process.env.HACK_HOME = home;
  await mkdirOwnedFixture(join(root, ".hack/.internal"), true);
  await writeOwnedFixture(
    join(root, ".hack/hack.config.json"),
    JSON.stringify({ name: "fixture", env: { default_overlay: "qa" } })
  );
  compose = JSON.stringify({
    name: "fixture",
    services: {
      worker: {
        image: "alpine:3.22",
        environment: { HACK_SERVICE_NAME: "authored" },
        volumes: ["data:/data:ro"],
      },
      web: { image: "alpine:3.22", volumes: ["data:/data"] },
    },
    volumes: { data: {} },
  });
  await writeFile(join(root, ".hack/docker-compose.yml"), compose);
});
afterEach(async () => {
  for (const key of KEYS) {
    restoreEnv(key, saved[key]);
  }
  await rm(root, { force: true, recursive: true });
  await rm(home, { force: true, recursive: true });
});
/** Hack's internal override as `hack up` stores it: private, in Hack's home. */
async function internalOverride(text = INTERNAL) {
  const path = legacyAdoptionInternalOverridePath(root);
  await mkdirOwnedFixture(dirname(path), true);
  await writeOwnedFixture(path, text);
  return path;
}
async function source() {
  return await acquireNativeConfigImportInputs({ projectRoot: root });
}
async function layer(value = CANARY) {
  await writeOwnedFixture(
    join(root, ".hack/hack.env.default.yaml"),
    JSON.stringify({
      version: 1,
      environment: "default",
      secretsprovider: "project_key",
      values: { global: { PRIVATE: value, EMPTY: "" } },
    })
  );
}
/** Synthetic raw-input fixture uses the same pure projections as the real writer; it performs no engine effects. */
async function generated(value = CANARY) {
  const env = renderManagedComposeEnvOverride({
    targetServices: ["web", "worker"],
    globalEnv: { PRIVATE: value, EMPTY: "" },
    serviceEnv: {
      web: { PRIVATE: value, EMPTY: "" },
      worker: { PRIVATE: value, EMPTY: "" },
    },
  });
  const runtime = buildRuntimeHostMetadataOverride({
    composeYamls: [compose],
    branch: null,
    devHost: `${defaultProjectSlugFromPath(root)}.hack`,
    aliasHost: null,
    composeProject: "fixture",
  });
  if (!(env && runtime)) {
    throw new Error("Fixture projections unexpectedly missing");
  }
  await writeOwnedFixture(
    join(root, ".hack/.internal/compose.runtime.override.yml"),
    runtime
  );
  await writeOwnedFixture(
    join(root, ".hack/.internal/compose.env.override.yml"),
    env
  );
}
async function refuses(run: () => Promise<unknown>) {
  let error: unknown;
  try {
    await run();
  } catch (caught: unknown) {
    error = caught;
  }
  expect(error).toBeInstanceOf(Error);
  if (!(error instanceof Error)) {
    throw new Error("Expected projection refusal");
  }
  expect(error.message).toContain("values omitted");
  expect(error.message).not.toContain(CANARY);
  expect(error.message).not.toContain(root);
  expect(error.message).not.toContain(home);
  expect(error.cause).toBeUndefined();
  return error;
}

test("absent generated directory remains an ordinary static source, while a symlink refuses", async () => {
  const directory = join(root, ".hack/.internal");
  await rm(directory, { recursive: true });
  expect(await hasLegacyComposeGeneratedSources(root)).toBe(false);
  await symlink(root, directory);
  await expect(hasLegacyComposeGeneratedSources(root)).rejects.toThrow(
    "values omitted"
  );
});

test("real canonical legacy writers produce exactly the privately qualified fragments", async () => {
  await layer();
  await generated();
  const envPath = join(root, ".hack/.internal/compose.env.override.yml");
  const runtimePath = join(
    root,
    ".hack/.internal/compose.runtime.override.yml"
  );
  // The current writer keeps only `${NAME}` references at rest, one shared
  // reference per global value (HACK-1317).
  const fromGlobal = {
    PRIVATE: { scope: "global" },
    EMPTY: { scope: "global" },
  };
  const expectedEnv = renderComposeEnvReferenceOverride({
    targetServices: ["web", "worker"],
    globalEnv: { PRIVATE: CANARY, EMPTY: "" },
    serviceEnv: {
      web: { PRIVATE: CANARY, EMPTY: "" },
      worker: { PRIVATE: CANARY, EMPTY: "" },
    },
    effectiveScopes: { web: fromGlobal, worker: fromGlobal },
  })?.text;
  const expectedRuntime = await readFile(runtimePath, "utf8");
  await rm(envPath);
  await rm(runtimePath);
  const project = await findProjectContextAtRoot({
    projectRoot: root,
    projectDirName: ".hack",
  });
  if (!project) {
    throw new Error("Expected real canonical fixture context");
  }
  const runtime = await resolveRuntimeHostMetadataOverride({
    project,
    composeFiles: [project.composeFile],
    branch: null,
    devHost: `${defaultProjectSlugFromPath(root)}.hack`,
    aliasHost: null,
    composeProject: "fixture",
  });
  const env = await resolveModernComposeEnvOverrides({
    project,
    targetServices: ["web", "worker"],
    allServiceNames: ["web", "worker"],
  });
  expect(runtime).toBe(runtimePath);
  expect(env?.composeFiles).toEqual([envPath]);
  expect(await readFile(runtimePath, "utf8")).toBe(expectedRuntime);
  expect(await readFile(envPath, "utf8")).toBe(expectedEnv ?? "");
  expect(await readFile(envPath, "utf8")).not.toContain(CANARY);
  expect(Object.values(env?.env ?? {})).toContain(CANARY);
  const projection = await LegacyComposeAdoptionProjection.acquire({
    source: await source(),
  });
  expect(JSON.stringify(await projection.resolve())).toBe("{}");
});

test("a generation saved with per-service references (before shared global references) still resolves", async () => {
  await layer();
  await generated();
  // The writer before HACK-1317 gave every service its own reference, even
  // for global values. A generation an earlier version saved over that file
  // must keep loading after the upgrade.
  const projection = {
    targetServices: ["web", "worker"],
    globalEnv: { PRIVATE: CANARY, EMPTY: "" },
    serviceEnv: {
      web: { PRIVATE: CANARY, EMPTY: "" },
      worker: { PRIVATE: CANARY, EMPTY: "" },
    },
  };
  const perService = renderComposeEnvReferenceOverride(projection);
  const fromGlobal = {
    PRIVATE: { scope: "global" },
    EMPTY: { scope: "global" },
  };
  const shared = renderComposeEnvReferenceOverride({
    ...projection,
    effectiveScopes: { web: fromGlobal, worker: fromGlobal },
  });
  if (!(perService && shared)) {
    throw new Error("Expected reference projections");
  }
  // The two forms differ, so this pins the per-service form specifically.
  expect(perService.text === shared.text).toBe(false);
  await writeFile(
    join(root, ".hack/.internal/compose.env.override.yml"),
    perService.text
  );
  const resolved = await (
    await LegacyComposeAdoptionProjection.acquire({ source: await source() })
  ).resolve();
  // The hash probe gets the per-service names and values that file needs.
  // Compared by flags only, so a failure never prints a value.
  expect(Object.keys(resolved.composeEnv).sort()).toEqual(
    Object.keys(perService.env).sort()
  );
  expect(
    Object.entries(perService.env).every(
      ([name, value]) => resolved.composeEnv[name] === value
    )
  ).toBe(true);
});

test("reference-form generated env still refuses a dropped managed key", async () => {
  await layer();
  await generated();
  const reference = renderComposeEnvReferenceOverride({
    targetServices: ["web", "worker"],
    globalEnv: { PRIVATE: CANARY },
    serviceEnv: {
      web: { PRIVATE: CANARY },
      worker: { PRIVATE: CANARY },
    },
  });
  await writeFile(
    join(root, ".hack/.internal/compose.env.override.yml"),
    reference?.text ?? ""
  );
  const projection = await LegacyComposeAdoptionProjection.acquire({
    source: await source(),
  });
  await refuses(() => projection.resolve());
});

test("projection binds exact ordered generated bytes and keeps managed values outside candidate/report", async () => {
  await layer();
  await generated();
  const projection = await LegacyComposeAdoptionProjection.acquire({
    source: await source(),
  });
  expect(JSON.stringify(projection)).toBe("{}");
  expect(JSON.stringify(projection.report)).not.toContain(CANARY);
  expect(JSON.stringify(projection.report)).not.toContain(root);
  expect(projection.report.files).toEqual([
    "docker-compose.yml",
    ".internal/compose.runtime.override.yml",
    ".internal/compose.env.override.yml",
  ]);
  const resolved = await projection.resolve();
  expect(JSON.stringify(resolved)).toBe("{}");
  expect(JSON.stringify(resolved.candidate)).not.toContain(CANARY);
  expect(resolved.globalEnv).toEqual({ PRIVATE: CANARY, EMPTY: "" });
  expect(resolved.composeFiles).toEqual([
    join(root, ".hack/docker-compose.yml"),
    join(root, ".hack/.internal/compose.runtime.override.yml"),
    join(root, ".hack/.internal/compose.env.override.yml"),
  ]);
  const legacy = await resolveProjectEnvConfig({
    projectRoot: root,
    projectDir: join(root, ".hack"),
    serviceNames: ["web", "worker"],
  });
  if (!legacy) {
    throw new Error("Expected synthetic legacy managed selection");
  }
  const legacyText = renderManagedComposeEnvOverride({
    targetServices: ["web", "worker"],
    globalEnv: legacy.globalEnv,
    serviceEnv: legacy.serviceEnv,
  });
  if (legacyText === null) {
    throw new Error("Expected synthetic legacy generated bytes");
  }
  expect(await readFile(resolved.composeFiles[2] ?? "", "utf8")).toBe(
    legacyText
  );
  const compiler = await managedEnvCompilerFixture(join(root, "compiler"));
  const input = new TextEncoder().encode(JSON.stringify(resolved.candidate));
  const compiled = await compileNativeConfig({ input, binary: compiler });
  expect(compiled.ok).toBe(true);
  const planned = await planNativeConfig({
    input,
    binary: compiler,
    envMetadata: {
      metadata_version: 1,
      overlay: resolved.metadata.overlay,
      overlay_exists: resolved.metadata.overlayExists,
      workloads: Object.fromEntries(
        ["worker", "web"].map((name) => [
          name,
          resolved.metadata.effectiveMetadata[name] ?? {},
        ])
      ),
      inactive_scopes: [],
    },
  });
  expect(planned.ok).toBe(true);
});

test.each([
  "added",
  "removed",
  "whitespace",
  "replaced",
  "symlink",
])("generated %s drift refuses before private delivery", async (kind) => {
  await layer();
  await generated();
  const path = join(root, ".hack/.internal/compose.env.override.yml");
  if (kind === "added") {
    await rm(path);
  }
  const projection = await LegacyComposeAdoptionProjection.acquire({
    source: await source(),
  });
  const original = kind === "added" ? "" : await readFile(path, "utf8");
  if (kind === "removed") {
    await rm(path);
  } else if (kind === "replaced") {
    await rm(path);
    await writeFile(path, original);
  } else if (kind === "symlink") {
    await rm(path);
    await symlink(join(root, ".hack/docker-compose.yml"), path);
  } else {
    await writeFile(path, `${original}\n`);
  }
  await refuses(() => projection.resolve());
});

test("missing or stale generated env provenance cannot silently drop managed values", async () => {
  await layer();
  const projection = await LegacyComposeAdoptionProjection.acquire({
    source: await source(),
  });
  await refuses(() => projection.resolve());
  await generated("unrelated-private-value");
  const stale = await LegacyComposeAdoptionProjection.acquire({
    source: await source(),
  });
  await refuses(() => stale.resolve());
});

test("metadata/freshness need no key and private secret fidelity uses the existing key owner", async () => {
  await writeOwnedFixture(
    join(root, PROJECT_ENV_KEY_FILENAME),
    "synthetic-key"
  );
  await setProjectEnvValue({
    projectRoot: root,
    projectDir: join(root, ".hack"),
    envName: null,
    scope: "global",
    key: "PRIVATE",
    value: CANARY,
    secret: true,
  });
  const text = renderManagedComposeEnvOverride({
    targetServices: ["web", "worker"],
    globalEnv: { PRIVATE: CANARY },
    serviceEnv: {
      web: { PRIVATE: CANARY },
      worker: { PRIVATE: CANARY },
    },
  });
  if (text === null) {
    throw new Error("Fixture projection missing");
  }
  await writeOwnedFixture(
    join(root, ".hack/.internal/compose.env.override.yml"),
    text
  );
  await rm(join(root, PROJECT_ENV_KEY_FILENAME));
  await mkdir(join(root, PROJECT_ENV_KEY_FILENAME));
  const projection = await LegacyComposeAdoptionProjection.acquire({
    source: await source(),
  });
  await projection.assertFresh();
  expect(JSON.stringify(projection.report)).not.toContain(CANARY);
  await refuses(() => projection.resolve());
  await rm(join(root, PROJECT_ENV_KEY_FILENAME), { recursive: true });
  await writeOwnedFixture(
    join(root, PROJECT_ENV_KEY_FILENAME),
    "synthetic-key"
  );
  expect((await projection.resolve()).globalEnv.PRIVATE).toBe(CANARY);
});

test("generated interpolation remains an explicit refusal, never a guessed expansion source", async () => {
  await layer("$UNBOUND_PRIVATE_SOURCE");
  await generated("$UNBOUND_PRIVATE_SOURCE");
  const projection = await LegacyComposeAdoptionProjection.acquire({
    source: await source(),
  });
  await refuses(() => projection.resolve());
});

test("caller option mutation and replacement signals cannot alter captured source admission", async () => {
  await layer();
  await generated();
  const controller = new AbortController();
  const opts = { source: await source(), signal: controller.signal };
  const pending = LegacyComposeAdoptionProjection.acquire(opts);
  opts.source = { ok: false, code: "changed" };
  const projection = await pending;
  expect((await projection.resolve()).globalEnv.PRIVATE).toBe(CANARY);
  controller.abort(CANARY);
  await refuses(() =>
    projection.resolve({ signal: new AbortController().signal })
  );
});

test("saved raw proof preserves metadata and ordered files without authored or key delivery", async () => {
  await layer();
  await generated();
  const captured = await source();
  if (!captured.ok) {
    throw new Error("Expected synthetic source");
  }
  const projection = await LegacyComposeAdoptionProjection.acquire({
    source: captured,
  });
  const resolved = await projection.resolve();
  const proof = structuredClone(resolved.projectionProof);
  expect(JSON.stringify(resolved)).not.toContain(proof.managedRevision);
  await rm(join(root, ".hack/hack.config.json"));
  await rm(join(root, ".hack/docker-compose.yml"));
  await mkdir(join(root, PROJECT_ENV_KEY_FILENAME));
  const read = () =>
    readSavedLegacyComposeAdoptionProjection({
      projectRoot: root,
      configText: captured.configText,
      composeText: captured.composeText,
      proof,
      checkOwner: async () => {},
    });
  const savedInputs = await read();
  expect(JSON.stringify(savedInputs)).toBe("{}");
  expect(savedInputs.candidate).toEqual(resolved.candidate);
  expect(savedInputs.metadata).toEqual(resolved.metadata);
  expect(savedInputs.composeFiles).toEqual([...resolved.composeFiles]);
  const path = join(root, ".hack/hack.env.default.yaml");
  await writeFile(path, `${await readFile(path, "utf8")}\n`);
  await refuses(read);
});

test.each([
  "compose.override.yml",
  "compose.cache.override.yml",
  "branch",
])("unqualified generated %s authority refuses", async (name) => {
  await layer();
  await generated();
  if (name === "branch") {
    await mkdirOwnedFixture(join(root, ".hack/.branch"));
  } else {
    await writeFile(join(root, ".hack/.internal", name), "services: {}\n");
  }
  await refuses(
    async () =>
      await LegacyComposeAdoptionProjection.acquire({ source: await source() })
  );
});

test("projection binds Hack's internal override in hack up's file order (HACK-2967)", async () => {
  await layer();
  await generated();
  const base = join(root, ".hack/docker-compose.yml");
  const runtime = join(root, ".hack/.internal/compose.runtime.override.yml");
  const env = join(root, ".hack/.internal/compose.env.override.yml");
  // Without a stored override the proof binds its absence.
  const absent = await (
    await LegacyComposeAdoptionProjection.acquire({ source: await source() })
  ).resolve();
  expect(absent.composeFiles).toEqual([base, runtime, env]);
  expect(absent.projectionProof.generated.internal).toBeNull();

  const path = await internalOverride();
  expect(path.startsWith(`${join(home, "compose-overrides")}/`)).toBe(true);
  expect(path.endsWith("/@base.yml")).toBe(true);
  const projection = await LegacyComposeAdoptionProjection.acquire({
    source: await source(),
  });
  // The report lists the project's own files only.
  expect(projection.report.files).toEqual([
    "docker-compose.yml",
    ".internal/compose.runtime.override.yml",
    ".internal/compose.env.override.yml",
  ]);
  const resolved = await projection.resolve();
  expect(resolved.composeFiles).toEqual([base, path, runtime, env]);
  const info = await lstat(path);
  expect(resolved.projectionProof.generated.internal).toEqual({
    path,
    hash: createHash("sha256").update(INTERNAL).digest("hex"),
    info: {
      dev: info.dev,
      ino: info.ino,
      mode: info.mode,
      nlink: info.nlink,
      size: info.size,
      mtimeMs: info.mtimeMs,
      ctimeMs: info.ctimeMs,
      uid: info.uid,
    },
  });
  // Bytes and identity only: the proof never holds the override's content.
  expect(JSON.stringify(resolved.projectionProof)).not.toContain("192.0.2.53");
});

test.each([
  "added",
  "removed",
  "rewritten",
  "replaced",
])("an internal override %s after acquisition refuses before private delivery", async (kind) => {
  await layer();
  await generated();
  const path =
    kind === "added"
      ? legacyAdoptionInternalOverridePath(root)
      : await internalOverride();
  const projection = await LegacyComposeAdoptionProjection.acquire({
    source: await source(),
  });
  if (kind === "added") {
    await internalOverride();
  } else if (kind === "removed") {
    await rm(path);
  } else if (kind === "rewritten") {
    await writeFile(path, `${INTERNAL}\n`);
  } else {
    // The same bytes in a new file: only the identity proof can notice.
    await rm(path);
    await writeOwnedFixture(path, INTERNAL);
  }
  await refuses(() => projection.assertFresh());
  await refuses(() => projection.resolve());
});

test.each([
  "group-writable file",
  "group-writable folder",
  "symlink",
  "directory",
])("an unsafe internal override (%s) refuses", async (kind) => {
  await layer();
  await generated();
  const path = await internalOverride();
  if (kind === "group-writable file") {
    await chmod(path, 0o660);
  } else if (kind === "group-writable folder") {
    await chmod(dirname(path), 0o770);
  } else if (kind === "symlink") {
    await rm(path);
    await symlink(join(root, ".hack/docker-compose.yml"), path);
  } else {
    await rm(path);
    await mkdirOwnedFixture(path);
  }
  await refuses(
    async () =>
      await LegacyComposeAdoptionProjection.acquire({ source: await source() })
  );
});

test("a saved read names a changed internal override, and rollback's read releases it (HACK-2967)", async () => {
  await layer();
  await generated();
  const path = await internalOverride();
  const captured = await source();
  if (!captured.ok) {
    throw new Error("Expected synthetic source");
  }
  const resolved = await (
    await LegacyComposeAdoptionProjection.acquire({ source: captured })
  ).resolve();
  const proof = structuredClone(resolved.projectionProof);
  const read = (envOverride?: "released") =>
    readSavedLegacyComposeAdoptionProjection({
      projectRoot: root,
      configText: captured.configText,
      composeText: captured.composeText,
      proof,
      checkOwner: async () => {},
      ...(envOverride ? { envOverride } : {}),
    });
  expect((await read()).composeFiles).toEqual([...resolved.composeFiles]);
  const named = async () => {
    const error = await refuses(read);
    expect(error).toBeInstanceOf(LegacyAdoptionInternalOverrideChangedError);
    expect(error.message).toContain("compose-overrides/<project>/@base.yml");
    expect(error.message).toContain("changed");
    expect(error.message).not.toContain("192.0.2.53");
  };
  // The same bytes written again: a later `hack up` of another checkout or a
  // manual copy changes the identity, which is all the proof can trust.
  await rm(path);
  await writeOwnedFixture(path, INTERNAL);
  await named();
  await writeFile(path, INTERNAL.replace("192.0.2.80", "192.0.2.81"));
  await named();
  await rm(path);
  await named();
  // Rollback neither reads nor requires the file, and keeps its saved place
  // in the file list that the containers' label records.
  expect((await read("released")).composeFiles).toEqual([
    ...resolved.composeFiles,
  ]);
  // Another generated input changed as well: the generic refusal, since the
  // named sentence would then promise a rollback that still refuses.
  const runtime = join(root, ".hack/.internal/compose.runtime.override.yml");
  const runtimeText = await readFile(runtime, "utf8");
  await rm(runtime);
  await writeOwnedFixture(runtime, runtimeText);
  expect(await refuses(read)).not.toBeInstanceOf(
    LegacyAdoptionInternalOverrideChangedError
  );
  await refuses(() => read("released"));
});

test("a proof saved before Hack bound the internal override keeps reading as saved", async () => {
  await layer();
  await generated();
  const captured = await source();
  if (!captured.ok) {
    throw new Error("Expected synthetic source");
  }
  const resolved = await (
    await LegacyComposeAdoptionProjection.acquire({ source: captured })
  ).resolve();
  // An earlier version's proof has no entry for the internal override.
  const { internal: _unbound, ...generatedProof } = structuredClone(
    resolved.projectionProof.generated
  );
  const proof = {
    ...structuredClone(resolved.projectionProof),
    generated: generatedProof,
  };
  expect(Object.hasOwn(proof.generated, "internal")).toBe(false);
  const read = (envOverride?: "released") =>
    readSavedLegacyComposeAdoptionProjection({
      projectRoot: root,
      configText: captured.configText,
      composeText: captured.composeText,
      proof,
      checkOwner: async () => {},
      ...(envOverride ? { envOverride } : {}),
    });
  const files = [
    join(root, ".hack/docker-compose.yml"),
    join(root, ".hack/.internal/compose.runtime.override.yml"),
    join(root, ".hack/.internal/compose.env.override.yml"),
  ];
  expect((await read()).composeFiles).toEqual(files);
  // Its containers were never started with a stored override, so one that
  // appears later is not part of that adoption.
  await internalOverride();
  expect((await read()).composeFiles).toEqual(files);
  expect((await read("released")).composeFiles).toEqual(files);
});

test("the pending-switch env override hint releases the internal override", async () => {
  await layer();
  await generated();
  const path = await internalOverride();
  const resolved = await (
    await LegacyComposeAdoptionProjection.acquire({ source: await source() })
  ).resolve();
  const proof = structuredClone(resolved.projectionProof);
  const changed = () =>
    savedLegacyComposeEnvOverrideChanged({ projectRoot: root, proof });
  expect(await changed()).toBe(false);
  // A changed internal override is not an env override change, and the hint
  // still answers: completion then names the internal override itself.
  await writeFile(path, `${INTERNAL}\n`);
  expect(await changed()).toBe(false);
  const env = join(root, ".hack/.internal/compose.env.override.yml");
  const envText = await readFile(env, "utf8");
  await rm(env);
  await writeOwnedFixture(env, envText);
  expect(await changed()).toBe(true);
});
