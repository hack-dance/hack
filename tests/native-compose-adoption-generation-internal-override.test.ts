import { afterEach, beforeEach, expect } from "bun:test";
import { lstat, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { inspectLegacyComposeAdoptionResources } from "../src/lib/native-compose-adoption-binding.ts";
import {
  LegacyComposeAdoptedGenerationError,
  openLegacyComposeAdoptedGenerationStore,
} from "../src/lib/native-compose-adoption-generation.ts";
import { inspectLegacyComposeAdoptionSelection } from "../src/lib/native-compose-adoption-marker.ts";
import { planLegacyComposeAdoption } from "../src/lib/native-compose-adoption-plan.ts";
import { legacyAdoptionInternalOverridePath } from "../src/lib/native-compose-adoption-projection.ts";
import { inspectLegacyComposeRuntimeConfig } from "../src/lib/native-compose-adoption-runtime.ts";
import { setProjectEnvValue } from "../src/lib/project-env-config.ts";
import { restoreEnv } from "./helpers/env.ts";
import { managedEnvCompilerFixture } from "./helpers/managed-env-compiler.ts";
import { createAdoptionGenerationFixture } from "./helpers/native-compose-adoption-generation-fixture.ts";
import {
  mkdirOwnedFixture,
  writeOwnedFixture,
} from "./helpers/owned-fixture.ts";

/**
 * A project started by `hack up` (HACK-2967): its containers record Hack's
 * internal Compose override, kept in Hack's home, between the project's
 * Compose file and the generated overrides.
 */
const context = createAdoptionGenerationFixture();
const {
  test,
  CANARY,
  ID,
  stateRoot,
  managedGenerated,
  trackedManagedCheckout,
  artifactPath,
  refusal,
  readReceipt,
} = context;

/** Synthetic internal override in the shape `hack up` writes. */
const INTERNAL =
  "services:\n  db:\n    dns:\n      - 192.0.2.53\n    extra_hosts:\n      fixture.hack: 192.0.2.80\n";

let priorHome: string | undefined;
beforeEach(() => {
  // Hack's home for this case; no read reaches the developer's own.
  priorHome = process.env.HACK_HOME;
  process.env.HACK_HOME = join(context.root, "hack-home");
});
afterEach(() => {
  restoreEnv("HACK_HOME", priorHome);
});

async function storeInternalOverride(text = INTERNAL): Promise<string> {
  const path = legacyAdoptionInternalOverridePath(context.projectRoot);
  await mkdirOwnedFixture(dirname(path), true);
  await writeOwnedFixture(path, text);
  return path;
}

async function engineCommands(): Promise<string[][]> {
  return (await readFile(join(context.root, "commands"), "utf8"))
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
}

/** A published adoption whose container records `hack up`'s four files. */
async function publishedUpAdoption() {
  Reflect.deleteProperty(process.env, "CI");
  Reflect.deleteProperty(process.env, "HACK_EXECUTION_MODE");
  await trackedManagedCheckout();
  const generated = await managedGenerated();
  await writeFile(
    join(context.projectRoot, ".hack.secret.key"),
    "synthetic-v3-key"
  );
  await setProjectEnvValue({
    projectRoot: context.projectRoot,
    projectDir: join(context.projectRoot, ".hack"),
    envName: null,
    scope: "global",
    key: "MANAGED",
    value: CANARY,
    secret: true,
  });
  const internal = await storeInternalOverride();
  const files = [
    generated[0] ?? "",
    internal,
    generated[1] ?? "",
    generated[2] ?? "",
  ];
  context.container().configFiles = files.join(",");
  await context.save();
  const binary = await managedEnvCompilerFixture(
    join(context.root, "managed-compiler")
  );
  const store = await openLegacyComposeAdoptedGenerationStore({
    projectRoot: context.projectRoot,
  });
  try {
    const generation = await store.prepare({ binary });
    const meta = JSON.parse(
      await readFile(await artifactPath("manifest.json"), "utf8")
    );
    await store.publish({ generation, binary });
    return { files, internal, meta };
  } finally {
    await store.close();
  }
}

test("a project started by hack up is adopted with its internal override bound, then loads and rolls back", async () => {
  const { files, internal, meta } = await publishedUpAdoption();
  // The proof shape grew by one optional entry; no version moved.
  expect(meta.adoption_generation_version).toBe(3);
  expect(meta.projectionProof.projection_version).toBe(1);
  expect(meta.binding.composeFiles).toEqual(files);
  const bound = await lstat(internal);
  expect(meta.projectionProof.generated.internal).toMatchObject({
    path: internal,
    info: { dev: bound.dev, ino: bound.ino, size: bound.size },
  });
  expect(JSON.stringify(meta)).not.toContain("192.0.2.53");
  const receipt = JSON.parse(
    await readFile(join(stateRoot(), "receipt.json"), "utf8")
  );
  expect(receipt.adoption_receipt_version).toBe(3);

  const saved = await openLegacyComposeAdoptedGenerationStore({
    projectRoot: context.projectRoot,
    mode: "saved",
  });
  try {
    const before = (await engineCommands()).length;
    const active = await saved.loadActive();
    if (!active) {
      throw new Error("Expected active adopted generation");
    }
    await saved.withLease({
      generation: active,
      run: (input) => {
        expect(input.binding.containers[0]?.id).toBe(ID);
        return Promise.resolve();
      },
    });
    // Saved reads compare each label with its saved hash; Compose never
    // hashes the live files again.
    expect(
      (await engineCommands())
        .slice(before)
        .some(([kind]) => kind === "compose")
    ).toBe(false);
    await saved.rollback();
  } finally {
    await saved.close();
  }
  expect(
    await inspectLegacyComposeAdoptionSelection({
      projectRoot: context.projectRoot,
    })
  ).toBe("rolled-back");
  expect(await readFile(files[0] ?? "", "utf8")).toContain("name: fixture");
  expect(await readFile(internal, "utf8")).toBe(INTERNAL);
});

test("running rollback gives a stop path when a changed override blocks down", async () => {
  const { internal } = await publishedUpAdoption();
  const before = await readReceipt();
  await writeFile(internal, CANARY);
  context.fixture.running = true;
  await context.save();
  const saved = await openLegacyComposeAdoptedGenerationStore({
    projectRoot: context.projectRoot,
    mode: "saved",
  });
  try {
    await refusal(saved.loadActive(), "E_LEGACY_ADOPTION_INTERNAL_OVERRIDE");
    const rollback = saved.rollback();
    await refusal(rollback, "E_LEGACY_ADOPTION_UNSUPPORTED");
    await expect(rollback).rejects.toThrow("override changed");
    await expect(rollback).rejects.toThrow("without removing them");
    expect(await readReceipt()).toEqual(before);
    expect(await context.mutationCommands()).toEqual([]);
    context.fixture.running = false;
    await context.save();
    await saved.rollback();
    expect(await readFile(internal, "utf8")).toBe(CANARY);
    expect((await readReceipt()).publication.phase).toBe("rolled-back");
  } finally {
    await saved.close();
  }
});

for (const kind of ["rewritten", "replaced", "removed"] as const) {
  test(`an internal override ${kind} after adoption is refused as changed by name, and rollback still restores the originals`, async () => {
    const { files, internal } = await publishedUpAdoption();
    if (kind === "rewritten") {
      await writeFile(internal, INTERNAL.replace("192.0.2.80", "192.0.2.81"));
    } else if (kind === "replaced") {
      // The same bytes in a new file: only the identity proof notices.
      await rm(internal);
      await writeOwnedFixture(internal, INTERNAL);
    } else {
      await rm(internal);
    }
    const saved = await openLegacyComposeAdoptedGenerationStore({
      projectRoot: context.projectRoot,
      mode: "saved",
    });
    try {
      const pending = saved.loadActive();
      await refusal(pending, "E_LEGACY_ADOPTION_INTERNAL_OVERRIDE");
      const error = await pending.catch((caught: unknown) => caught);
      if (!(error instanceof LegacyComposeAdoptedGenerationError)) {
        throw new Error("Expected the named refusal");
      }
      expect(error.message).toContain("changed");
      expect(error.message).toContain(
        "compose-overrides/<project>/@base.yml in Hack's home"
      );
      expect(error.message).toContain("hack config adopt --rollback");
      expect(error.message).not.toContain(context.root);
      expect(error.message).not.toContain("192.0.2");
      expect((await readReceipt()).publication.phase).toBe("active");
      // Rollback never reads or writes the override, so it is released.
      await saved.rollback();
    } finally {
      await saved.close();
    }
    expect(
      await inspectLegacyComposeAdoptionSelection({
        projectRoot: context.projectRoot,
      })
    ).toBe("rolled-back");
    expect(await readFile(files[0] ?? "", "utf8")).toContain("name: fixture");
    expect(
      await Bun.file(
        join(context.projectRoot, ".hack/hack.project.json")
      ).exists()
    ).toBe(false);
  });
}

test("a saved recheck over hack up's file list uses the saved hashes; a fresh one hashes the exact ordered files", async () => {
  const projectDir = join(context.projectRoot, ".hack");
  const base = join(projectDir, "docker-compose.yml");
  const runtime = join(projectDir, ".internal/compose.runtime.override.yml");
  const internal = legacyAdoptionInternalOverridePath(context.projectRoot);
  // No env override: only the internal override selects the saved hashes.
  const files = [base, internal, runtime];
  context.container().configFiles = files.join(",");
  await context.save();
  const { intent } = planLegacyComposeAdoption({
    configText: await readFile(join(projectDir, "hack.config.json"), "utf8"),
    composeText: await readFile(base, "utf8"),
  });
  if (!intent) {
    throw new Error("expected a verified storage intent");
  }
  const binding = await inspectLegacyComposeAdoptionResources({
    root: context.projectRoot,
    intent,
    composeFiles: files,
  });
  const composeRuns = async () =>
    (await engineCommands()).filter(([kind]) => kind === "compose");
  const savedProof = [{ id: ID, service: "db", hash: "d".repeat(64) }];
  const before = (await composeRuns()).length;
  expect(
    await inspectLegacyComposeRuntimeConfig({
      binding,
      composeFile: base,
      saved: savedProof,
    })
  ).toEqual(savedProof);
  expect((await composeRuns()).length).toBe(before);
  // Preparation has no saved proof: Compose hashes the three files in order.
  expect(
    await inspectLegacyComposeRuntimeConfig({ binding, composeFile: base })
  ).toEqual(savedProof);
  const fresh = (await composeRuns()).at(-1) ?? [];
  expect(
    fresh.flatMap((arg, index) => (fresh[index - 1] === "--file" ? [arg] : []))
  ).toEqual(files);
  // A container whose label left its saved hash is refused either way.
  context.fixture.configHash = "e".repeat(64);
  await context.save();
  await expect(
    inspectLegacyComposeRuntimeConfig({
      binding,
      composeFile: base,
      saved: savedProof,
    })
  ).rejects.toThrow("values omitted");
});
