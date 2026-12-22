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
    expect(
      await Bun.file(resolve(import.meta.dir, "..", ACTIVITY)).text()
    ).toBe(activityCatalog());
    expect(await Bun.file(resolve(import.meta.dir, "..", MCP)).text()).toBe(
      await mcpCatalog()
    );
    expect(await Bun.file(resolve(import.meta.dir, "..", ASSETS)).text()).toBe(
      globalAssets()
    );
    expect(await Bun.file(resolve(import.meta.dir, "..", PLIST)).text()).toBe(
      daemonPlistTemplate()
    );
    expect(await Bun.file(resolve(import.meta.dir, "..", UNIT)).text()).toBe(
      daemonUnitTemplate()
    );
    expect(await Bun.file(resolve(import.meta.dir, "..", DOCKER)).text()).toBe(
      dockerCatalog()
    );
    expect(await Bun.file(resolve(import.meta.dir, "..", DOCTOR)).text()).toBe(
      doctorCatalog()
    );
    expect(
      await Bun.file(resolve(import.meta.dir, "..", INSPECTION)).text()
    ).toBe(inspectionCatalog());
    expect(await Bun.file(resolve(import.meta.dir, "..", AGENTS)).text()).toBe(
      agentText()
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
    await symlink(
      resolve(import.meta.dir, "../src"),
      join(scratch, "src"),
      "dir"
    );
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
    expect(await Bun.file(join(scratch, AGENTS)).text()).toBe(agentText());
    expect(await Bun.file(join(scratch, ACTIVITY)).text()).toBe(
      activityCatalog()
    );
    expect(await Bun.file(join(scratch, MCP)).text()).toBe(await mcpCatalog());
    expect(await Bun.file(join(scratch, ASSETS)).text()).toBe(globalAssets());
    expect(await Bun.file(join(scratch, PLIST)).text()).toBe(
      daemonPlistTemplate()
    );
    expect(await Bun.file(join(scratch, UNIT)).text()).toBe(
      daemonUnitTemplate()
    );
    expect(await Bun.file(join(scratch, DOCKER)).text()).toBe(dockerCatalog());
    expect(await Bun.file(join(scratch, DOCTOR)).text()).toBe(doctorCatalog());
    expect(await Bun.file(join(scratch, INSPECTION)).text()).toBe(
      inspectionCatalog()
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
