import { join } from "node:path";

import { createMonorepoFixture, randomProjectName } from "../fixture.ts";
import { expect, expectExit, type Scenario } from "../harness.ts";

/**
 * `hack init --auto` in a repo without .hack/ must be fully non-interactive
 * and generate the native-format project file (`.hack/hack.config.json` with
 * `schema_version`, no Compose file and no `hack.project.json`), env yaml,
 * and `.hack/.gitignore`.
 */
export const initScenario: Scenario = {
  name: "init",
  tier: "local",
  summary: "hack init --auto scaffolds native-format .hack/ non-interactively",
  run: async (ctx) => {
    const name = randomProjectName();
    const fixture = await createMonorepoFixture({
      parentDir: ctx.tempRoot,
      withHackConfig: false,
      name,
    });

    const result = await ctx.cli({
      args: ["init", "--auto", "--name", name],
      cwd: fixture.root,
    });
    expectExit({
      result,
      codes: [0],
      message: "hack init --auto should succeed without prompting",
    });

    const configText = await Bun.file(
      join(fixture.hackDir, "hack.config.json")
    ).text();
    const config = JSON.parse(configText) as Record<string, unknown>;
    expect({
      that: config.schema_version === 1,
      message: `hack.config.json schema_version should be 1, got "${String(config.schema_version)}"`,
      result,
    });
    expect({
      that: config.name === name,
      message: `hack.config.json name should be "${name}", got "${String(config.name)}"`,
      result,
    });
    expect({
      that: config.dev_host === `${name}.hack.local`,
      message: "hack.config.json dev_host should use the new-project default",
      result,
    });

    expect({
      that: await Bun.file(
        join(fixture.hackDir, "hack.env.default.yaml")
      ).exists(),
      message: "init should create .hack/hack.env.default.yaml",
      result,
    });
    for (const absent of ["docker-compose.yml", "hack.project.json"]) {
      expect({
        that: !(await Bun.file(join(fixture.hackDir, absent)).exists()),
        message: `default init should not create .hack/${absent}`,
        result,
      });
    }

    const validate = await ctx.cli({
      args: ["config", "validate"],
      cwd: fixture.root,
    });
    expectExit({
      result: validate,
      codes: [0],
      message:
        "hack config validate should accept the native project file init wrote",
    });

    const hackGitignore = await Bun.file(
      join(fixture.hackDir, ".gitignore")
    ).text();
    for (const entry of [".internal/", ".branch/", ".env.state.json"]) {
      expect({
        that: hackGitignore.includes(entry),
        message: `init should write ${entry} to the committed .hack/.gitignore`,
        result,
      });
    }

    const rerun = await ctx.cli({
      args: ["init", "--auto", "--name", name],
      cwd: fixture.root,
    });
    expect({
      that: rerun.exitCode !== 0,
      message:
        "hack init --auto should refuse to overwrite an existing .hack/ (non-zero exit)",
      result: rerun,
    });
  },
};
