import { mkdir } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { renderCliReferenceMarkdown } from "../src/cli/reference.ts";
import { CLI_SPEC } from "../src/cli/spec.ts";
import { mcpCatalog } from "../src/mcp/catalog.ts";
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
} from "./export-cli-spec.ts";

/**
 * Regenerates the reference and the Rust CLI’s static inputs.
 *
 * Run via `bun run docs:cli-reference`. A drift test
 * (tests/cli-reference-docs.test.ts) compares the committed files to their
 * source renderers.
 */
async function main(): Promise<void> {
  const outPath = resolve(import.meta.dir, "..", "docs", "reference", "cli.md");
  const markdown = renderCliReferenceMarkdown({ cli: CLI_SPEC });
  await mkdir(dirname(outPath), { recursive: true });
  await Bun.write(outPath, markdown);
  const catalog = resolve(
    import.meta.dir,
    "../packages/hack-cli/commands.jsonl"
  );
  await mkdir(dirname(catalog), { recursive: true });
  await Bun.write(catalog, cliCatalog(CLI_SPEC));
  const activity = resolve(dirname(catalog), "activity.json");
  await Bun.write(activity, activityCatalog());
  process.stdout.write(`wrote ${activity}\n`);
  const mcp = resolve(dirname(catalog), "mcp.json");
  await Bun.write(mcp, await mcpCatalog());
  process.stdout.write(`wrote ${mcp}\n`);
  const assets = resolve(dirname(catalog), "global-assets.json");
  await Bun.write(assets, globalAssets());
  process.stdout.write(`wrote ${assets}\n`);
  const plist = resolve(dirname(catalog), "hackd.plist.in");
  await Bun.write(plist, daemonPlistTemplate());
  process.stdout.write(`wrote ${plist}\n`);
  const unit = resolve(dirname(catalog), "hackd.service.in");
  await Bun.write(unit, daemonUnitTemplate());
  process.stdout.write(`wrote ${unit}\n`);
  const docker = resolve(dirname(catalog), "docker.json");
  await Bun.write(docker, dockerCatalog());
  process.stdout.write(`wrote ${docker}\n`);
  const doctor = resolve(dirname(catalog), "doctor.json");
  await Bun.write(doctor, doctorCatalog());
  process.stdout.write(`wrote ${doctor}\n`);
  const inspection = resolve(dirname(catalog), "inspection.json");
  await Bun.write(inspection, inspectionCatalog());
  process.stdout.write(`wrote ${inspection}\n`);
  const agents = resolve(dirname(catalog), "agent-text.json");
  await Bun.write(agents, agentText());
  // Match the repository hook. The line-oriented command catalog and
  // service templates have their own byte formats.
  const biome = Bun.resolveSync("@biomejs/biome/bin/biome", import.meta.dir);
  const json = [activity, mcp, assets, docker, doctor, inspection, agents];
  await Bun.$`${process.execPath} ${biome} format --write ${json}`
    .cwd(resolve(import.meta.dir, ".."))
    .quiet();
  process.stdout.write(`wrote ${agents}\n`);
  process.stdout.write(`wrote ${catalog}\n`);
  process.stdout.write(`wrote ${outPath}\n`);
}

await main();
