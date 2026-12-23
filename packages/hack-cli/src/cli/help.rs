//! Native rendering of the public grouped help layout. Keep the option and
//! positional data shared with clap, including the boundary for child argv.
use super::{Invocation, OptionSpec, Registry, Spec, VERSION, base};
use std::collections::HashSet;

struct Page(Vec<String>);

impl Page {
    fn paragraph(&mut self, line: impl Into<String>) {
        self.0.push(line.into());
        self.0.push(String::new());
    }

    fn table(&mut self, heading: &str, rows: Vec<(String, String)>) {
        if rows.is_empty() {
            return;
        }
        self.0.push(heading.into());
        // The public layout counts UTF-16 units, including in value hints.
        let width = rows
            .iter()
            .map(|(name, _)| name.encode_utf16().count())
            .max()
            .unwrap_or(0)
            + 2;
        for (name, summary) in rows {
            let padding = " ".repeat(width - name.encode_utf16().count());
            self.0.push(format!("  {name}{padding}{summary}"));
        }
        self.0.push(String::new());
    }

    fn options<'a>(&mut self, heading: &str, options: impl Iterator<Item = &'a OptionSpec<'a>>) {
        let mut seen = HashSet::new();
        let rows = options
            .filter(|opt| seen.insert((opt.long, opt.short)))
            .map(|opt| {
                let mut name = format!("--{}", opt.long);
                if let Some(short) = opt.short {
                    name.push_str(&format!(", -{short}"));
                }
                if !opt.flag {
                    name.push(' ');
                    name.push_str(opt.hint.as_deref().unwrap_or("<value>"));
                }
                let mut desc = opt.description.clone();
                if let Some(default) = &opt.default {
                    desc.push_str(&format!(" (default: {default})"));
                }
                (name, desc)
            })
            .collect();
        self.table(heading, rows);
    }
}

impl Spec<'_> {
    fn arguments(&self) -> String {
        let mut result = String::new();
        for arg in &self.positionals {
            result.push(' ');
            result.push(if arg.required { '<' } else { '[' });
            result.push_str(arg.name);
            if arg.multiple {
                result.push_str("...");
            }
            result.push(if arg.required { '>' } else { ']' });
        }
        result
    }

    fn entry(&self, prefix: &str) -> (String, String) {
        (
            format!("{prefix} {}{}", self.name, self.arguments()),
            self.summary.clone(),
        )
    }
}

impl Registry<'static> {
    fn root_page(&self, launcher: &str, all: bool) -> Page {
        let mut page = Page(Vec::new());
        page.paragraph(format!("{launcher} v{VERSION} — {}", self.summary));
        page.paragraph(format!("Usage:\n  {launcher} <command> [options]"));
        if !self.highlights.is_empty() {
            page.0.push("Core promises:".into());
            for (i, line) in self.highlights.iter().enumerate() {
                page.0.push(format!("  {}. {line}", i + 1));
            }
            page.0.push(String::new());
        }
        for group in &self.groups {
            let mut rows = Vec::new();
            let mut hidden = 0;
            for cmd in self.commands.iter().filter(|cmd| cmd.group == group.group) {
                if !all && cmd.group == "Beta" {
                    hidden += 1;
                    continue;
                }
                rows.push(cmd.entry(launcher));
                if cmd.expand {
                    let prefix = format!("{launcher} {}", cmd.name);
                    rows.extend(cmd.subcommands.iter().map(|c| c.entry(&prefix)));
                }
            }
            if hidden > 0 {
                let plural = if hidden == 1 { "" } else { "s" };
                page.paragraph(format!("{}\n  {hidden} experimental command{plural} hidden — run `{launcher} help --all` to show them.", group.heading));
            }
            rows.sort_by(|a, b| a.0.cmp(&b.0));
            page.table(&group.heading, rows);
        }
        page.options("Global options:", self.builtins.iter().chain(&self.globals));
        page.paragraph("Tip:\n  Use `--help` after any command to see command-specific help.");
        page
    }

    fn command_page(&self, cmd: &Spec, prefix: &str) -> Page {
        let mut page = Page(Vec::new());
        let args = cmd.arguments();
        let passthrough = cmd.positionals.iter().find(|pos| pos.passthrough);
        page.paragraph(format!("{prefix}{args} — {}", cmd.summary));
        let usage = if !cmd.subcommands.is_empty() {
            format!("{prefix}{args} <subcommand> [options]")
        } else if passthrough.is_some() {
            format!("{prefix} [options]{args}")
        } else {
            format!("{prefix}{args} [options]")
        };
        page.paragraph(format!("Usage:\n  {usage}"));
        if let Some(arg) = passthrough {
            let name = arg.name;
            let note = if arg.multiple {
                format!(
                    "Everything from `<{name}>` on is passed to the command unchanged, including flags such as `--version` or `--help`."
                )
            } else {
                format!(
                    "`<{name}>` is one argument: quote a command that has its own arguments or flags, as in `\"npm --version\"`."
                )
            };
            page.paragraph(format!(
                "{note} Put Hack options before it; a leading `--` is optional."
            ));
        }
        if cmd.group == "Beta" {
            page.paragraph("Status: Unsupported experimental workflow");
        }
        if let Some(desc) = cmd.description.as_deref().filter(|s| !s.is_empty()) {
            page.paragraph(desc);
        }
        page.table(
            "Subcommands:",
            cmd.subcommands.iter().map(|c| c.entry(prefix)).collect(),
        );
        page.options(
            "Options:",
            cmd.options
                .iter()
                .chain(&self.globals)
                .chain(&self.builtins),
        );
        page
    }

    pub fn help(&self, request: &Invocation, launcher: &str) -> Option<String> {
        let explicit = request.path == "help" && !request.flag("help");
        let mut prefix = launcher.to_owned();
        let mut commands = &self.commands;
        let mut matched = None;
        // "help <path>" resolves the longest recognized prefix. "--help"
        // uses the exact subcommand already matched by clap.
        let path: Vec<_> = if explicit {
            request.values("@path").collect()
        } else {
            request.path.split_ascii_whitespace().collect()
        };
        for name in path {
            let Some(cmd) = commands.iter().find(|c| c.name == name) else {
                if explicit {
                    break;
                }
                return None;
            };
            prefix.push(' ');
            prefix.push_str(name);
            matched = Some(cmd);
            commands = &cmd.subcommands;
        }
        let page = match matched {
            Some(cmd) => self.command_page(cmd, &prefix),
            None => self.root_page(launcher, request.flag("all")),
        };
        let mut command = base("hack").override_help(page.0.join("\n"));
        Some(command.render_help().to_string())
    }
}
