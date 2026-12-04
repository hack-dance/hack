import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

import {
  PROJECT_COMPOSE_FILENAME,
  PROJECT_CONFIG_FILENAME,
} from "../src/constants.ts";
import { setProjectEnvValue } from "../src/lib/project-env-config.ts";
import { resolveProjectMeta } from "../src/lib/project-meta.ts";

const tempDirs = new Set<string>();

afterEach(async () => {
  for (const tempDir of tempDirs) {
    await rm(tempDir, { recursive: true, force: true });
  }
  tempDirs.clear();
});

test("direct project metadata refuses mixed native inputs before legacy parsing", async () => {
  const repoRoot = await mkdtemp(join(tmpdir(), "hack-project-meta-native-"));
  tempDirs.add(repoRoot);
  const projectDir = join(repoRoot, ".hack");
  await mkdir(projectDir);
  const composeFile = join(projectDir, PROJECT_COMPOSE_FILENAME);
  await writeFile(composeFile, "invalid legacy compose:");
  const marker = join(projectDir, "hack.project.json");
  await writeFile(marker, "{invalid-native");
  await expect(
    resolveProjectMeta({
      projectName: "native",
      repoRoot,
      projectDir,
      composeFile,
    })
  ).rejects.toThrow("E_NATIVE_PROJECT_CONFLICT");
  expect(await readFile(marker, "utf8")).toBe("{invalid-native");
  expect(await readFile(composeFile, "utf8")).toBe("invalid legacy compose:");
});

test("resolveProjectMeta reads modern env config repos without a legacy contract", async () => {
  const repoRoot = await mkdtemp(join(tmpdir(), "hack-project-meta-"));
  tempDirs.add(repoRoot);

  const projectRoot = resolve(repoRoot, "repo");
  const projectDir = resolve(projectRoot, ".hack");
  await mkdir(projectDir, { recursive: true });

  const composeFile = resolve(projectDir, PROJECT_COMPOSE_FILENAME);
  await writeFile(composeFile, "services:\n  api: {}\n  web: {}\n");
  await writeFile(
    resolve(projectDir, PROJECT_CONFIG_FILENAME),
    `${JSON.stringify(
      {
        name: "project-meta-test",
        dev_host: "project-meta.hack",
      },
      null,
      2
    )}\n`
  );

  await setProjectEnvValue({
    projectRoot,
    projectDir,
    envName: null,
    scope: "global",
    key: "GLOBAL_FLAG",
    value: "1",
    secret: false,
  });
  await setProjectEnvValue({
    projectRoot,
    projectDir,
    envName: null,
    scope: "api",
    key: "SERVICE_TOKEN",
    value: "secret-token",
    secret: true,
  });

  const meta = await resolveProjectMeta({
    projectName: "project-meta-test",
    repoRoot: projectRoot,
    projectDir,
    composeFile,
  });

  expect(meta.env.contractExists).toBe(true);
  expect(meta.env.contractPath).toEndWith(".hack/hack.env.default.yaml");
  expect(meta.env.contractParseError).toBeNull();
  expect(meta.env.missingRequired).toEqual([]);
  expect(meta.env.vars.some((value) => value.key === "GLOBAL_FLAG")).toBe(true);
  expect(meta.env.vars.some((value) => value.key === "SERVICE_TOKEN")).toBe(
    true
  );
});

test("resolveProjectMeta downgrades malformed modern env config to metadata parse errors", async () => {
  const repoRoot = await mkdtemp(join(tmpdir(), "hack-project-meta-"));
  tempDirs.add(repoRoot);

  const projectRoot = resolve(repoRoot, "repo");
  const projectDir = resolve(projectRoot, ".hack");
  await mkdir(projectDir, { recursive: true });

  const composeFile = resolve(projectDir, PROJECT_COMPOSE_FILENAME);
  await writeFile(composeFile, "services:\n  api: {}\n");
  await writeFile(
    resolve(projectDir, PROJECT_CONFIG_FILENAME),
    `${JSON.stringify(
      {
        name: "project-meta-bad-env",
        dev_host: "project-meta-bad.hack",
      },
      null,
      2
    )}\n`
  );
  await writeFile(
    resolve(projectDir, "hack.env.default.yaml"),
    // Version 2 is a real layer format; 3 is the unknown one.
    "version: 3\nenvironment: default\nsecretsprovider: project_key\nvalues: {}\n"
  );

  const meta = await resolveProjectMeta({
    projectName: "project-meta-bad-env",
    repoRoot: projectRoot,
    projectDir,
    composeFile,
  });

  expect(meta.env.contractExists).toBe(true);
  expect(meta.env.contractPath).toEndWith(".hack/hack.env.default.yaml");
  expect(meta.env.contractParseError).toContain(
    "Env config version must be 1 or 2."
  );
  expect(meta.env.vars).toEqual([]);
  expect(meta.env.missingRequired).toEqual([]);
});
