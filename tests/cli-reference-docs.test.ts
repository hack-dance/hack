import { afterEach, describe, expect, test } from "bun:test";
import {
  copyFile,
  mkdir,
  mkdtemp,
  realpath,
  rm,
  symlink,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  activityCatalog,
  agentText,
  cliCatalog,
  daemonPlistTemplate,
  daemonUnitTemplate,
  dockerCatalog,
  doctorCatalog,
  globalAssets,
  inspectionCatalog,
} from "../scripts/export-cli-spec.ts";
import { renderCliReferenceMarkdown } from "../src/cli/reference.ts";
import { CLI_SPEC } from "../src/cli/spec.ts";
import { mcpCatalog } from "../src/mcp/catalog.ts";
import { fixtureChildren } from "./helpers/fixture-children.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const DOCS_PATH = resolve(import.meta.dir, "..", "docs", "reference", "cli.md");
const CATALOG = "packages/hack-cli/commands.jsonl";
const MCP = "packages/hack-cli/mcp.json";
const ASSETS = "packages/hack-cli/global-assets.json";
const PLIST = "packages/hack-cli/hackd.plist.in";
const UNIT = "packages/hack-cli/hackd.service.in";
const DOCKER = "packages/hack-cli/docker.json";
const DOCTOR = "packages/hack-cli/doctor.json";
const INSPECTION = "packages/hack-cli/inspection.json";
const ACTIVITY = "packages/hack-cli/activity.json";
const AGENTS = "packages/hack-cli/agent-text.json";
const JSON_CATALOGS = {
  [ACTIVITY]: activityCatalog,
  [MCP]: mcpCatalog,
  [ASSETS]: globalAssets,
  [DOCKER]: dockerCatalog,
  [DOCTOR]: doctorCatalog,
  [INSPECTION]: inspectionCatalog,
  [AGENTS]: agentText,
};
const catalogPath = resolve(import.meta.dir, "..", CATALOG);
const children = fixtureChildren("projected CLI reference");
let scratch: string | undefined;
afterEach(async () => {
  await children.stopAll();
  if (scratch) {
    await rm(scratch, { recursive: true, force: true });
    scratch = undefined;
  }
});

describe("generated CLI reference", () => {
  test("docs/reference/cli.md matches CLI_SPEC (run: bun run docs:cli-reference)", async () => {
    const committed = await Bun.file(DOCS_PATH).text();
    const rendered = renderCliReferenceMarkdown({ cli: CLI_SPEC });
    expect(committed).toBe(rendered);
    expect(await Bun.file(catalogPath).text()).toBe(cliCatalog(CLI_SPEC));
    // Verify source data and key order here. The scratch run below compares
    // the exact formatted bytes of each catalog.
    for (const [path, render] of Object.entries(JSON_CATALOGS)) {
      const data: unknown = await Bun.file(
        resolve(import.meta.dir, "..", path)
      ).json();
      expect(`${JSON.stringify(data, null, 2)}\n`).toBe(await render());
    }
    expect(await Bun.file(resolve(import.meta.dir, "..", PLIST)).text()).toBe(
      daemonPlistTemplate()
    );
    expect(await Bun.file(resolve(import.meta.dir, "..", UNIT)).text()).toBe(
      daemonUnitTemplate()
    );
  });

  test("reference covers every top-level command", () => {
    const rendered = renderCliReferenceMarkdown({ cli: CLI_SPEC });
    for (const command of CLI_SPEC.commands) {
      expect(rendered).toContain(`hack ${command.name}`);
    }
  });

  test("documented generator renders exact source in scratch without changing committed docs", async () => {
    const original = await Bun.file(DOCS_PATH).text();
    const originalCatalog = await Bun.file(catalogPath).text();
    scratch = await realpath(
      await mkdtemp(join(tmpdir(), "hack-cli-reference-"))
    );
    await mkdir(join(scratch, "scripts"));
    const source = resolve(
      import.meta.dir,
      "../scripts/generate-cli-reference.ts"
    );
    const script = join(scratch, "scripts/generate-cli-reference.ts");
    await copyFile(source, script);
    await copyFile(
      resolve(import.meta.dir, "../scripts/export-cli-spec.ts"),
      join(scratch, "scripts/export-cli-spec.ts")
    );
    for (const directory of ["src", "node_modules"]) {
      await symlink(
        resolve(import.meta.dir, "..", directory),
        join(scratch, directory),
        "dir"
      );
    }
    for (const name of ["biome.jsonc", ".gitignore"]) {
      await copyFile(resolve(import.meta.dir, "..", name), join(scratch, name));
    }
    expect(await Bun.file(script).text()).toBe(await Bun.file(source).text());
    const result = await children.run({
      cmd: [process.execPath, script],
      cwd: scratch,
      env: privateCliEnv({
        root: scratch,
        env: { PATH: join(scratch, "empty-path") },
      }),
    });
    expect(result.exitCode, result.stderr).toBe(0);
    expect(await Bun.file(join(scratch, "docs/reference/cli.md")).text()).toBe(
      renderCliReferenceMarkdown({ cli: CLI_SPEC })
    );
    expect(await Bun.file(join(scratch, CATALOG)).text()).toBe(
      cliCatalog(CLI_SPEC)
    );
    for (const path of Object.keys(JSON_CATALOGS)) {
      expect(await Bun.file(join(scratch, path)).text()).toBe(
        await Bun.file(resolve(import.meta.dir, "..", path)).text()
      );
    }
    expect(await Bun.file(join(scratch, PLIST)).text()).toBe(
      daemonPlistTemplate()
    );
    expect(await Bun.file(join(scratch, UNIT)).text()).toBe(
      daemonUnitTemplate()
    );
    expect(await Bun.file(DOCS_PATH).text()).toBe(original);
    expect(await Bun.file(catalogPath).text()).toBe(originalCatalog);
  });

  test("experimental commands are listed but not expanded", () => {
    const rendered = renderCliReferenceMarkdown({ cli: CLI_SPEC });
    expect(rendered).toContain("## Experimental (unsupported)");
    expect(rendered).not.toContain("## `hack node pair`");
  });
});
