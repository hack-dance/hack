import { resolve } from "node:path";
import type { CliContext, CommandArgs } from "../cli/command.ts";
import { CliUsageError, defineCommand, withHandler } from "../cli/command.ts";
import { optPath, optProject } from "../cli/options.ts";
import { resolveRegisteredProjectOption } from "../cli/project-selector.ts";
import { MissingProjectContextError } from "../lib/missing-project-error.ts";
import type { ProjectContext } from "../lib/project.ts";
import { findProjectContext } from "../lib/project.ts";
import { upsertProjectRegistration } from "../lib/projects-registry.ts";
import { logger } from "../ui/logger.ts";

const options = [optPath, optProject] as const;

const tuiSpec = defineCommand({
  name: "tui",
  summary: "Open the project TUI (services + logs)",
  group: "Project",
  options,
  positionals: [],
  subcommands: [],
} as const);

export const tuiCommand = withHandler(tuiSpec, handleTui);

type TuiArgs = CommandArgs<typeof options, readonly []>;

async function handleTui({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: TuiArgs;
}): Promise<number> {
  if (!process.stdout.isTTY) {
    logger.error({
      message: "TUI requires a TTY. Run this from an interactive terminal.",
    });
    return 1;
  }

  const project = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });

  const { runProjectDashboard } = await import("../ui/terminal-view.ts");
  return await runProjectDashboard({ project });
}

async function resolveProjectForArgs(opts: {
  readonly ctx: CliContext;
  readonly pathOpt: string | undefined;
  readonly projectOpt: string | undefined;
}): Promise<ProjectContext> {
  if (opts.pathOpt && opts.projectOpt !== undefined) {
    throw new CliUsageError("Use either --path or --project (not both).");
  }

  if (opts.projectOpt !== undefined) {
    const fromRegistry = await resolveRegisteredProjectOption({
      projectOpt: opts.projectOpt,
    });
    await touchProjectRegistration(fromRegistry);
    return fromRegistry;
  }

  const startDir = opts.pathOpt
    ? resolve(opts.ctx.cwd, opts.pathOpt)
    : opts.ctx.cwd;
  const project = await requireProjectContext(startDir);
  await touchProjectRegistration(project);
  return project;
}

async function requireProjectContext(
  startDir: string
): Promise<ProjectContext> {
  const ctx = await findProjectContext(startDir);
  if (!ctx) {
    throw new MissingProjectContextError();
  }
  return ctx;
}

async function touchProjectRegistration(
  project: ProjectContext
): Promise<void> {
  const outcome = await upsertProjectRegistration({ project });
  if (outcome.status === "conflict") {
    logger.warn({
      message: [
        `Project name conflict: "${outcome.conflictName}" is already registered at ${outcome.existing.repoRoot}`,
        `Incoming project dir: ${outcome.incoming.projectDir}`,
        "Tip: rename one project (hack.config.json name) to keep names unique.",
      ].join("\n"),
    });
  }
}
