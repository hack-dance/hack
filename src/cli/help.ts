import { currentLauncherCommand } from "../lib/candidate-launcher.ts";
import { renderHackBanner } from "../lib/hack-banner.ts";
import { gumFormat, isGumAvailable } from "../ui/gum.ts";
import { isColorDisabledByEnv } from "../ui/terminal.ts";
import type {
  AnyCommandSpec,
  CliGroup,
  CliSpec,
  OptionSpec,
} from "./command.ts";
import {
  builtinOptions,
  renderArgsFromPositionals,
  resolveCommand,
} from "./command.ts";

export interface HelpRenderOptions {
  /**
   * Include experimental (Beta-group) commands in root help. Defaults to
   * true for the pure renderers (stable programmatic contract); the CLI
   * print path hides them unless `hack help --all` is used.
   */
  readonly showExperimental?: boolean;
}

export function renderHelpForPath(
  cli: CliSpec,
  positionals: readonly string[],
  opts?: HelpRenderOptions
): string {
  const resolved = resolveCommand(cli, positionals);
  const matchedNames = resolved.path.map((c) => c.name);
  return resolved.command
    ? renderCommandHelp(cli, resolved.command, matchedNames)
    : renderRootHelp(cli, {
        showExperimental: opts?.showExperimental !== false,
      });
}

export function renderHelpMarkdownForPath(
  cli: CliSpec,
  positionals: readonly string[],
  opts?: HelpRenderOptions
): string {
  const resolved = resolveCommand(cli, positionals);
  const matchedNames = resolved.path.map((c) => c.name);
  return resolved.command
    ? renderCommandHelpMarkdown(cli, resolved.command, matchedNames)
    : renderRootHelpMarkdown(cli, {
        showExperimental: opts?.showExperimental !== false,
      });
}

export async function printHelpForPath(
  cli: CliSpec,
  positionals: readonly string[],
  opts?: HelpRenderOptions
): Promise<void> {
  // The printed CLI surface hides experimental commands by default; the
  // pure render* functions keep them visible for programmatic callers.
  const renderOpts: HelpRenderOptions = {
    showExperimental: opts?.showExperimental === true,
  };
  const banner = await renderHackBanner({ trimEmpty: true });
  const printedCli =
    cli.name === "hack" ? { ...cli, name: currentLauncherCommand([]) } : cli;
  const markdown = renderHelpMarkdownForPath(
    printedCli,
    positionals,
    renderOpts
  );
  const markdownWithBanner =
    banner.length > 0
      ? `\`\`\`text\n${banner}\n\`\`\`\n\n${markdown}`
      : markdown;
  if (isPrettyHelpEnabled()) {
    const res = await gumFormat({
      type: "markdown",
      input: markdownWithBanner,
    });
    if (res.ok) {
      writeStdout(res.value);
      return;
    }
  }

  const plain = renderHelpForPath(printedCli, positionals, renderOpts);
  const plainWithBanner = banner.length > 0 ? `${banner}\n\n${plain}` : plain;
  writeStdout(plainWithBanner);
}

function isPrettyHelpEnabled(): boolean {
  if (!process.stdout.isTTY) {
    return false;
  }
  if (isColorDisabledByEnv()) {
    return false;
  }
  return isGumAvailable();
}

function countExperimentalRootCommands(cli: CliSpec): number {
  return cli.commands.filter((command) => command.group === "Beta").length;
}

function renderExperimentalHiddenLine(cli: CliSpec): string {
  const count = countExperimentalRootCommands(cli);
  return `${count} experimental command${count === 1 ? "" : "s"} hidden — run \`${cli.name} help --all\` to show them.`;
}

function writeStdout(text: string): void {
  process.stdout.write(text.endsWith("\n") ? text : `${text}\n`);
}

function renderRootHelp(
  cli: CliSpec,
  opts: { readonly showExperimental: boolean }
): string {
  const lines: string[] = [];

  lines.push(`${cli.name} v${cli.version} — ${cli.summary}`);
  lines.push("");
  lines.push("Usage:");
  lines.push(`  ${cli.name} <command> [options]`);
  lines.push("");

  if (cli.highlights && cli.highlights.length > 0) {
    lines.push("Core promises:");
    for (const [index, highlight] of cli.highlights.entries()) {
      lines.push(`  ${index + 1}. ${highlight}`);
    }
    lines.push("");
  }

  const grouped = groupRootEntries(cli);
  for (const group of groupsInOrder()) {
    const entries = grouped.get(group);
    if (!entries || entries.length === 0) {
      continue;
    }
    if (group === "Beta" && !opts.showExperimental) {
      lines.push(`${groupLabel(group)}:`);
      lines.push(`  ${renderExperimentalHiddenLine(cli)}`);
      lines.push("");
      continue;
    }
    lines.push(groupHeading(group));
    lines.push(...renderEntryLines(entries));
    lines.push("");
  }

  const rootOptions = dedupeOptions([
    ...builtinOptions(),
    ...cli.globalOptions,
  ]);
  if (rootOptions.length > 0) {
    lines.push("Global options:");
    lines.push(...renderOptionLines(rootOptions));
    lines.push("");
  }
  lines.push("Tip:");
  lines.push("  Use `--help` after any command to see command-specific help.");
  lines.push("");

  return lines.join("\n");
}

function renderRootHelpMarkdown(
  cli: CliSpec,
  opts: { readonly showExperimental: boolean }
): string {
  const lines: string[] = [];

  lines.push(`## ${cli.name} v${cli.version}`);
  lines.push("");
  lines.push(mdEscape(cli.summary));
  lines.push("");
  lines.push("### Usage");
  lines.push("");
  lines.push("```bash");
  lines.push(`${cli.name} <command> [options]`);
  lines.push("```");
  lines.push("");

  if (cli.highlights && cli.highlights.length > 0) {
    lines.push("### Core promises");
    lines.push("");
    for (const highlight of cli.highlights) {
      lines.push(`1. ${mdEscape(highlight)}`);
    }
    lines.push("");
  }

  const grouped = groupRootEntries(cli);
  for (const group of groupsInOrder()) {
    const entries = grouped.get(group);
    if (!entries || entries.length === 0) {
      continue;
    }
    if (group === "Beta" && !opts.showExperimental) {
      lines.push(`### ${groupLabel(group)}`);
      lines.push("");
      lines.push(mdEscape(renderExperimentalHiddenLine(cli)));
      lines.push("");
      continue;
    }
    lines.push(`### ${groupLabel(group)}`);
    lines.push("");
    const summary = groupSummary(group);
    if (summary) {
      lines.push(mdEscape(`${capitalize(summary)}.`));
      lines.push("");
    }
    lines.push(...renderEntriesTableMarkdown(entries));
    lines.push("");
  }

  const rootOptions = dedupeOptions([
    ...builtinOptions(),
    ...cli.globalOptions,
  ]);
  if (rootOptions.length > 0) {
    lines.push("### Global options");
    lines.push("");
    lines.push(...renderOptionsTableMarkdown(rootOptions));
    lines.push("");
  }

  lines.push(
    "> Tip: Use `--help` after any command to see command-specific help."
  );
  lines.push("");

  return lines.join("\n");
}

type RootEntry = {
  readonly group: CliGroup;
  readonly invocation: string;
  readonly summary: string;
};

function groupRootEntries(cli: CliSpec): Map<CliGroup, RootEntry[]> {
  const map = new Map<CliGroup, RootEntry[]>();
  const push = (group: CliGroup, entry: RootEntry) => {
    const arr = map.get(group) ?? [];
    arr.push(entry);
    map.set(group, arr);
  };

  for (const cmd of cli.commands) {
    if (cmd.expandInRootHelp && cmd.subcommands.length > 0) {
      push(cmd.group, {
        group: cmd.group,
        invocation: buildInvocation(cli.name, [cmd.name], cmd),
        summary: cmd.summary,
      });
      for (const sub of cmd.subcommands) {
        const invocation = buildInvocation(cli.name, [cmd.name, sub.name], sub);
        push(cmd.group, { group: cmd.group, invocation, summary: sub.summary });
      }
      continue;
    }

    const invocation = buildInvocation(cli.name, [cmd.name], cmd);
    push(cmd.group, { group: cmd.group, invocation, summary: cmd.summary });
  }

  for (const [group, entries] of map.entries()) {
    map.set(
      group,
      [...entries].sort((a, b) => a.invocation.localeCompare(b.invocation))
    );
  }

  return map;
}

function renderCommandHelp(
  cli: CliSpec,
  command: AnyCommandSpec,
  matchedPath: readonly string[]
): string {
  const lines: string[] = [];

  const invocation = buildInvocation(cli.name, matchedPath, command);
  lines.push(`${invocation} — ${command.summary}`);
  lines.push("");
  lines.push("Usage:");
  lines.push(
    `  ${renderCommandUsage(invocation, command, [cli.name, ...matchedPath].join(" "))}`
  );
  lines.push("");
  const passthroughNote = renderPassthroughNote(command);
  if (passthroughNote) {
    lines.push(passthroughNote);
    lines.push("");
  }

  if (command.group === "Beta") {
    lines.push("Status: Unsupported experimental workflow");
    lines.push("");
  }

  if (command.description) {
    lines.push(command.description);
    lines.push("");
  }

  if (command.subcommands.length > 0) {
    lines.push("Subcommands:");
    const entries = command.subcommands.map((sub) => ({
      group: command.group,
      invocation: buildInvocation(cli.name, [...matchedPath, sub.name], sub),
      summary: sub.summary,
    }));
    lines.push(...renderEntryLines(entries));
    lines.push("");
  }

  const options = dedupeOptions([
    ...command.options,
    ...cli.globalOptions,
    ...builtinOptions(),
  ]);
  if (options.length > 0) {
    lines.push("Options:");
    lines.push(...renderOptionLines(options));
    lines.push("");
  }

  return lines.join("\n");
}

function renderCommandHelpMarkdown(
  cli: CliSpec,
  command: AnyCommandSpec,
  matchedPath: readonly string[]
): string {
  const lines: string[] = [];

  const invocation = buildInvocation(cli.name, matchedPath, command);
  lines.push(`## ${mdCode(invocation)}`);
  lines.push("");
  lines.push(mdEscape(command.summary));
  lines.push("");

  lines.push("### Usage");
  lines.push("");
  lines.push("```bash");
  lines.push(
    renderCommandUsage(
      invocation,
      command,
      [cli.name, ...matchedPath].join(" ")
    )
  );
  lines.push("```");
  lines.push("");
  const passthroughNote = renderPassthroughNote(command);
  if (passthroughNote) {
    lines.push(mdEscape(passthroughNote));
    lines.push("");
  }

  if (command.group === "Beta") {
    lines.push("> Status: Unsupported experimental workflow.");
    lines.push("");
  }

  if (command.description) {
    lines.push(mdEscape(command.description));
    lines.push("");
  }

  if (command.positionals.length > 0) {
    lines.push("### Arguments");
    lines.push("");
    lines.push(...renderPositionalsMarkdown(command.positionals));
    lines.push("");
  }

  if (command.subcommands.length > 0) {
    lines.push("### Subcommands");
    lines.push("");
    const entries = command.subcommands.map((sub) => ({
      group: command.group,
      invocation: buildInvocation(cli.name, [...matchedPath, sub.name], sub),
      summary: sub.summary,
    }));
    lines.push(...renderEntriesTableMarkdown(entries));
    lines.push("");
  }

  const options = dedupeOptions([
    ...command.options,
    ...cli.globalOptions,
    ...builtinOptions(),
  ]);
  if (options.length > 0) {
    lines.push("### Options");
    lines.push("");
    lines.push(...renderOptionsTableMarkdown(options));
    lines.push("");
  }

  return lines.join("\n");
}

function renderCommandUsage(
  invocation: string,
  command: AnyCommandSpec,
  base: string
): string {
  const hasSubcommands = command.subcommands.length > 0;
  if (hasSubcommands) {
    return `${invocation} <subcommand> [options]`;
  }
  const args = renderArgsFromPositionals(command.positionals);
  // Options must precede a child command: everything after it is the child's.
  return passthroughPositionalName(command) && args
    ? `${base} [options] ${args}`
    : `${invocation} [options]`;
}

function passthroughPositionalName(
  command: AnyCommandSpec
): string | undefined {
  return command.positionals.find((p) => p.passthrough === true)?.name;
}

/** One line explaining where a child command's own argv begins. */
function renderPassthroughNote(command: AnyCommandSpec): string | undefined {
  const spec = command.positionals.find((p) => p.passthrough === true);
  if (!spec) {
    return;
  }
  if (spec.multiple !== true) {
    return `\`<${spec.name}>\` is one argument: quote a command that has its own arguments or flags, as in \`"npm --version"\`. Put Hack options before it; a leading \`--\` is optional.`;
  }
  return `Everything from \`<${spec.name}>\` on is passed to the command unchanged, including flags such as \`--version\` or \`--help\`. Put Hack options before it; a leading \`--\` is optional.`;
}

function buildInvocation(
  cliName: string,
  path: readonly string[],
  cmd: AnyCommandSpec
): string {
  const args = renderArgsFromPositionals(cmd.positionals);
  const base = [cliName, ...path].join(" ");
  return args ? `${base} ${args}` : base;
}

function renderEntryLines(entries: readonly RootEntry[]): string[] {
  const width = Math.max(...entries.map((e) => e.invocation.length), 0);
  return entries.map(
    (e) => `  ${padRight(e.invocation, width + 2)}${e.summary}`
  );
}

function renderOptionLines(options: readonly OptionSpec[]): string[] {
  const formatted = options.map(formatOption);
  const width = Math.max(...formatted.map((f) => f.left.length), 0);
  return formatted.map(
    ({ left, right }) => `  ${padRight(left, width + 2)}${right}`
  );
}

function renderEntriesTableMarkdown(entries: readonly RootEntry[]): string[] {
  const lines: string[] = [];
  lines.push("| Command | Summary |");
  lines.push("| --- | --- |");
  for (const e of entries) {
    lines.push(`| ${mdCode(e.invocation)} | ${mdEscape(e.summary)} |`);
  }
  return lines;
}

function renderOptionsTableMarkdown(options: readonly OptionSpec[]): string[] {
  const lines: string[] = [];
  lines.push("| Option | Description |");
  lines.push("| --- | --- |");
  for (const o of options) {
    const { left, right } = formatOption(o);
    lines.push(`| ${mdCode(left)} | ${mdEscape(right)} |`);
  }
  return lines;
}

function renderPositionalsMarkdown(
  positionals: readonly {
    readonly name: string;
    readonly description?: string;
  }[]
): string[] {
  const lines: string[] = [];
  lines.push("| Arg | Description |");
  lines.push("| --- | --- |");
  for (const p of positionals) {
    lines.push(`| ${mdCode(p.name)} | ${mdEscape(p.description ?? "")} |`);
  }
  return lines;
}

function formatOption(o: OptionSpec): {
  readonly left: string;
  readonly right: string;
} {
  const parts: string[] = [];
  parts.push(o.long);
  if (o.short) {
    parts.push(o.short);
  }

  const hint = o.type === "boolean" ? "" : ` ${o.valueHint ?? "<value>"}`;
  const left = `${parts.join(", ")}${hint}`;
  const right = o.defaultValue
    ? `${o.description} (default: ${o.defaultValue})`
    : o.description;
  return { left, right };
}

function dedupeOptions(options: readonly OptionSpec[]): OptionSpec[] {
  const seen = new Set<string>();
  const out: OptionSpec[] = [];
  for (const o of options) {
    const key = `${o.long}|${o.short ?? ""}`;
    if (seen.has(key)) {
      continue;
    }
    seen.add(key);
    out.push(o);
  }
  return out;
}

function padRight(text: string, width: number): string {
  return text.length >= width ? text : text + " ".repeat(width - text.length);
}

function groupsInOrder(): readonly CliGroup[] {
  return [
    "Global",
    "Project",
    "Integrations",
    "Beta",
    "Extensions",
    "Agents",
    "Diagnostics",
    "Secrets",
    "Fun",
  ] as const;
}

function groupLabel(group: CliGroup): string {
  return (
    {
      Global: "Global commands",
      Project: "Core workflows",
      Integrations: "Env and host commands",
      Beta: "Unsupported experimental",
      Extensions: "Extension commands",
      Agents: "Agent integrations (optional)",
      Diagnostics: "Diagnostics",
      Secrets: "Secrets",
      Fun: "Fun",
      Internal: "Internal",
    } satisfies Record<CliGroup, string>
  )[group];
}

/**
 * One line saying what a root help group is for, so a reader can tell the core
 * product from optional surfaces without opening each command.
 */
function groupSummary(group: CliGroup): string | undefined {
  const summaries: Partial<Record<CliGroup, string>> = {
    Global: "machine-wide setup, and status across projects",
    Project:
      "start, stop and inspect a project, its branch instances and sessions",
    Integrations:
      "project env and secrets, and host commands that receive them",
    Agents: "opt-in skills and MCP for coding agents; Hack works without them",
    Diagnostics: "check, repair and update the local setup",
  };
  return summaries[group];
}

/** Plain-text group heading: `Label:` or `Label: summary`. */
function groupHeading(group: CliGroup): string {
  const summary = groupSummary(group);
  return summary ? `${groupLabel(group)}: ${summary}` : `${groupLabel(group)}:`;
}

function capitalize(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1);
}

function mdCode(text: string): string {
  return `\`${text}\``;
}

function mdEscape(text: string): string {
  return text.replaceAll("|", "\\|");
}
