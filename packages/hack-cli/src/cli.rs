//! The same schema drives the clap parser, help and the reference manual.
//! Never parse a child program's options as Hack flags. In particular a child
//! --json must not change what is written to the parent's standard output.

use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Deserialize;
use std::{ffi::OsString, sync::LazyLock};

mod help;
mod usage;
pub(crate) use usage::Parsed;

pub const VERSION: &str = env!("HACK_CLI_VERSION");

#[derive(Deserialize)]
pub struct Registry<'a> {
    summary: String,
    highlights: Vec<String>,
    groups: Vec<Group>,
    #[serde(borrow)]
    globals: Vec<OptionSpec<'a>>,
    builtins: Vec<OptionSpec<'a>>,
    #[serde(skip)]
    commands: Vec<Spec<'a>>,
}

#[derive(Deserialize)]
struct Group {
    group: String,
    heading: String,
}

#[derive(Deserialize)]
struct Spec<'a> {
    parent: &'a str,
    name: &'a str,
    group: &'a str,
    summary: String,
    description: Option<String>,
    #[serde(default)]
    expand: bool,
    handler: bool,
    #[serde(flatten)]
    selection: Selection,
    options: Vec<OptionSpec<'a>>,
    positionals: Vec<Positional<'a>>,
    #[serde(skip)]
    subcommands: Vec<Self>,
}

#[derive(Deserialize)]
struct OptionSpec<'a> {
    long: &'a str,
    short: Option<char>,
    flag: bool,
    hint: Option<String>,
    description: String,
    default: Option<String>,
}

#[derive(Deserialize)]
struct Positional<'a> {
    name: &'a str,
    #[serde(default)]
    multiple: bool,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    passthrough: bool,
}

// The reference generator emits parents before their children. Keep the
// catalog local to the executable, including on a machine without Bun.
pub static CLI: LazyLock<Registry<'static>> = LazyLock::new(|| {
    let mut rows = include_str!("../commands.jsonl").lines();
    let mut catalog: Registry =
        serde_json::from_str(rows.next().expect("CLI catalog header")).expect("CLI catalog");
    for row in rows {
        let spec: Spec = serde_json::from_str(row).expect("CLI command");
        let mut siblings = &mut catalog.commands;
        for parent in spec.parent.split_ascii_whitespace() {
            siblings = &mut siblings
                .iter_mut()
                .find(|cmd| cmd.name == parent)
                .expect("parent before child")
                .subcommands;
        }
        siblings.push(spec);
    }
    catalog
});

fn base(name: &'static str) -> Command {
    Command::new(name)
        .disable_version_flag(true)
        .disable_help_flag(true)
        .disable_help_subcommand(true)
        .args_override_self(true)
}

impl OptionSpec<'static> {
    fn arg(&self) -> Arg {
        let mut arg = Arg::new(self.long).long(self.long);
        if let Some(short) = self.short {
            arg = arg.short(short);
        }
        if self.flag {
            arg.action(ArgAction::SetTrue)
        } else {
            arg.action(ArgAction::Set)
        }
    }
}

impl Spec<'static> {
    fn command(&self) -> Command {
        self.populate(base(self.name))
    }

    fn populate(&self, command: Command) -> Command {
        let mut command = command.args(self.options.iter().map(|opt| {
            let arg = opt.arg();
            if matches!(self.parent, "" | "daemon") && self.name == "logs" && opt.long == "tail" {
                return arg.num_args(0..=1).default_missing_value("200");
            }
            if self.parent == "the" && self.name == "planet" && opt.long == "variant" {
                return arg.num_args(0..=1).default_missing_value("cycle");
            }
            arg
        }));
        for pos in &self.positionals {
            // Some commands have a positional and an option with the same name.
            let mut arg = Arg::new(format!("@{}", pos.name)).value_name(pos.name);
            if pos.multiple {
                arg = arg.num_args(1..);
                if pos.passthrough {
                    arg = arg.trailing_var_arg(true);
                }
            }
            // Allow help for a command without its required positional values.
            // Validate these before dispatch after inspecting the global flags.
            command = command.arg(arg);
        }
        command.subcommands(self.subcommands.iter().map(Spec::command))
    }
}

#[derive(Clone, Default, Deserialize)]
pub struct Selection {
    #[serde(default)]
    pub shared_env: bool,
    #[serde(default)]
    pub shared_project: bool,
    pub sensitive_error: Option<String>,
}

pub struct Invocation {
    pub selection: Selection,
    pub path: String,
    pub args: ArgMatches,
    pub handler: bool,
    pub missing_required: Option<&'static str>,
}

impl Invocation {
    /// New flags must reach the command that implements them. Clap also
    /// populates default entries for boolean flags the caller did not set.
    pub fn only(&self, allowed: &[&str]) -> bool {
        self.args.ids().all(|id| {
            self.args.value_source(id.as_str()) != Some(clap::parser::ValueSource::CommandLine)
                || allowed.contains(&id.as_str())
        })
    }

    /// `--tail` uses the CLI's number syntax. Native snapshots need at
    /// least one line. A live subscription may start at the current end.
    pub(crate) fn native_tail(&self, follow: bool) -> Option<u16> {
        let value = self.value("tail").and_then(finite_number).unwrap_or(200.);
        let min = if follow { 0. } else { 1. };
        (value.fract() == 0. && (min..=1000.).contains(&value)).then_some(value as u16)
    }

    pub(crate) fn follows_logs(&self) -> bool {
        use std::io::IsTerminal;
        self.path == "logs"
            && (self.flag("follow")
                || (!self.flag("no-follow")
                    && !self.flag("no-interactive")
                    && std::io::stdout().is_terminal()
                    && crate::settings::non_interactive() == Some(false)))
    }

    pub fn flag(&self, name: &str) -> bool {
        self.args.try_get_one::<bool>(name).ok().flatten() == Some(&true)
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        self.args
            .try_get_one::<String>(name)
            .ok()
            .flatten()
            .map(String::as_str)
    }

    pub fn values(&self, name: &str) -> impl Iterator<Item = &str> {
        self.args
            .try_get_many::<String>(name)
            .ok()
            .flatten()
            .into_iter()
            .flatten()
            .map(String::as_str)
    }
}

/// Convert a JS numeric tail to a slice offset. Nonpositive and
/// fractional values between zero and one both mean the whole file.
pub(crate) fn tail_count(raw: &str) -> Option<usize> {
    finite_number(raw).map(|value| value as usize)
}

/// The CLI reads numeric options as finite ECMAScript numbers. Keep the
/// fractional part until the handler decides whether it needs an integer.
pub(crate) fn finite_number(raw: &str) -> Option<f64> {
    let raw = crate::settings::trim(raw);
    if raw.is_empty() {
        return Some(0.);
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if raw.get(..2).is_some_and(|s| s.eq_ignore_ascii_case(prefix)) {
            let digits = &raw[2..];
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return None;
            }
            if let Ok(n) = u64::from_str_radix(digits, radix) {
                return Some(n as f64);
            }
            // Very large counts still select the entire daemon log.
            let value = digits.chars().try_fold(0.0f64, |n, c| {
                Some(n * radix as f64 + c.to_digit(radix)? as f64)
            })?;
            return value.is_finite().then_some(value);
        }
    }
    let value = raw.parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

impl Registry<'static> {
    pub(crate) fn doctor_browser_url(&self) -> bool {
        self.commands.iter().any(|spec| {
            spec.name == "doctor" && spec.options.iter().any(|opt| opt.long == "browser-url")
        })
    }

    fn command(&self) -> Command {
        base("hack")
            .no_binary_name(true)
            .args(
                self.globals
                    .iter()
                    .chain(&self.builtins)
                    .map(|opt| opt.arg().global(true)),
            )
            .subcommands(self.commands.iter().map(|spec| {
                // Let clap select the root, including globals before the name.
                // Only the selected subtree needs options and positionals.
                base(spec.name).defer(|command| {
                    let spec = CLI
                        .commands
                        .iter()
                        .find(|s| s.name == command.get_name())
                        .expect("registered top-level command");
                    spec.populate(command)
                })
            }))
    }

    pub fn parse(&self, argv: &[OsString]) -> Option<Invocation> {
        let mut args = self.command().try_get_matches_from(argv).ok()?;
        let mut commands = &self.commands;
        let mut path = Vec::new();
        let mut command = None;
        while let Some((name, sub)) = args.remove_subcommand() {
            let matched = commands.iter().find(|c| c.name == name)?;
            command = Some(matched);
            commands = &matched.subcommands;
            path.push(matched.name);
            args = sub;
        }
        // The defaulted number option consumes a separate word only when
        // it is finite. Otherwise that word is a service or a usage error.
        // Check every occurrence before clap's last-value override can hide
        // an earlier option. For project logs, reparse the service as a
        // positional. Only the copied argv changes, and only on this path.
        if path == ["daemon", "logs"] || path == ["logs"] {
            let mut normalized = None;
            for (i, pair) in argv.windows(2).enumerate() {
                if pair[0] == "--" {
                    break;
                }
                if pair[0] == "--tail"
                    && pair[1].to_str().is_some_and(|value| {
                        !value.starts_with('-') && finite_number(value).is_none()
                    })
                {
                    if path == ["daemon", "logs"] {
                        return None;
                    }
                    normalized.get_or_insert_with(|| argv.to_vec())[i] =
                        OsString::from("--tail=200");
                }
            }
            if let Some(corrected) = normalized {
                return self.parse(&corrected);
            }
        }
        let missing_required = command.and_then(|cmd| {
            cmd.positionals
                .iter()
                .find(|pos| {
                    pos.required && !pos.multiple && !args.contains_id(&format!("@{}", pos.name))
                })
                .map(|p| p.name)
        });
        Some(Invocation {
            path: path.join(" "),
            args,
            handler: command.is_some_and(|c| c.handler),
            selection: command.map(|c| c.selection.clone()).unwrap_or_default(),
            missing_required,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Invocation {
        CLI.parse(&args.iter().map(OsString::from).collect::<Vec<_>>())
            .unwrap()
    }

    #[test]
    fn misplaced_options_and_value_errors_stop_at_the_child_boundary() {
        let check = |args: &[&str]| match CLI
            .interpret(&args.iter().map(OsString::from).collect::<Vec<_>>())
        {
            Some(Parsed::Usage {
                command,
                json,
                message,
            }) => Some((command.path, json, message)),
            _ => None,
        };
        for args in [
            &["logs", "--env=redacted", "--json"][..],
            &["logs", "--env", "redacted", "--json"],
        ] {
            let (path, json, msg) = check(args).unwrap();
            assert_eq!(path, "logs");
            assert!(json);
            assert_eq!(msg, r#"Option(s) not valid for "logs": --env"#);
        }
        for args in [
            &["logs", "--", "--env"][..],
            &["exec", "web", "--", "tool", "--env", "private"],
            &["run", "web", "tool", "--json"],
            &["x", "child", "--env=hidden"],
            &["logs", "--env", "redacted", "--help"],
        ] {
            assert!(check(args).is_none(), "{args:?}");
        }
        let (_, json, msg) = check(&["logs", "--env", "--json"]).unwrap();
        assert!(json && msg.contains("ambiguous"));
        for args in [
            &["exec", "web", "--bad=canary", "tool", "--json"][..],
            &["env", "exec", "--bad=canary", "--", "tool", "--json"],
            &["session", "exec", "main", "tool", "canary", "--json"],
        ] {
            let (_, json, msg) = check(args).unwrap();
            assert!(!json && !msg.contains("canary"), "{args:?}");
        }
    }

    #[test]
    fn leading_options_cannot_turn_their_values_into_commands() {
        let read = |args: &[&str]| {
            CLI.interpret(&args.iter().map(OsString::from).collect::<Vec<_>>())
                .unwrap()
        };
        for (args, path) in [
            (&["-dp", "up", "down", "--help"][..], "down"),
            (&["-dp", "up", "--help"], ""),
            (&["--path", "down", "up", "--help"], "up"),
            (&["-hp", "up", "down"], "down"),
        ] {
            let Parsed::Command(cmd) = read(args) else {
                panic!("{args:?}")
            };
            assert!(cmd.flag("help"));
            assert_eq!(cmd.path, path);
        }
        let Parsed::Usage { message, json, .. } = read(&["-dp", "up", "down", "--json"]) else {
            panic!()
        };
        assert!(json);
        assert_eq!(message, r#"Option(s) not valid for "down": --detach"#);
        let Parsed::Command(cmd) = read(&["-dp", "up", "up", "web"]) else {
            panic!()
        };
        assert_eq!(cmd.path, "up");
        assert_eq!(cmd.value("path"), Some("up"));
        assert!(cmd.flag("detach"));
        let Parsed::Usage { message, .. } = read(&["help", "--=canary"]) else {
            panic!()
        };
        assert!(!message.contains("canary"));
    }

    #[test]
    fn dispatch_inventory_covers_every_handler_once() {
        use std::collections::BTreeSet;

        let mut remaining = BTreeSet::new();
        for row in include_str!("../commands.jsonl").lines().skip(1) {
            let spec: Spec = serde_json::from_str(row).unwrap();
            if spec.handler {
                remaining.insert(
                    format!("{} {}", spec.parent, spec.name)
                        .trim_start()
                        .to_owned(),
                );
            }
        }

        let inventory = include_str!("../COMPATIBILITY.md");
        let mut totals = std::collections::BTreeMap::new();
        let count = remaining.len();
        for row in inventory.lines() {
            let mut columns = row.split('|').skip(1).map(str::trim);
            let Some(owner @ ("Rust" | "Mixed" | "Excluded")) = columns.next() else {
                continue;
            };
            let commands = columns.next().unwrap();
            let sources = columns.next().unwrap();
            assert!(
                sources.contains("../../src/commands/"),
                "missing TypeScript owner for {commands}"
            );
            for entry in commands.split(',') {
                let name = entry.trim().trim_matches('`');
                assert!(remaining.remove(name), "unknown or repeated handler {name}");
                *totals.entry(owner).or_insert(0usize) += 1;
            }
        }
        assert!(
            remaining.is_empty(),
            "handlers missing from inventory: {remaining:?}"
        );
        assert!(inventory.contains(&format!("{count} callable entries ")));
        for (owner, n) in totals {
            assert!(
                inventory.contains(&format!("**{owner}** covers {n} ")),
                "dispatch inventory should report {n} {owner} entries"
            );
        }
    }

    #[test]
    fn registry_has_unambiguous_commands_and_arguments() {
        CLI.command().debug_assert();
        // Exercise deferred clap subtrees and confirm all nested paths occur
        // exactly once, including commands hidden from ordinary root help.
        fn verify(nodes: &[Spec], prefix: &str) -> usize {
            let mut count = 0;
            for node in nodes {
                assert_eq!(node.parent, prefix);
                assert!(!node.summary.is_empty());
                let path = format!("{prefix} {}", node.name);
                let path = path.trim_start();
                let args = path
                    .split(' ')
                    .chain(["--help"])
                    .map(OsString::from)
                    .collect::<Vec<_>>();
                let request = CLI
                    .parse(&args)
                    .unwrap_or_else(|| panic!("bad command {path}"));
                assert_eq!(request.path, path);
                assert!(
                    CLI.help(&request, "hack")
                        .unwrap()
                        .starts_with(&format!("hack {path} "))
                );
                count += 1 + verify(&node.subcommands, path);
            }
            count
        }
        assert_eq!(
            verify(&CLI.commands, "") + 1,
            include_str!("../commands.jsonl").lines().count()
        );
    }

    #[test]
    fn global_flags_and_log_selection_survive_deferred_parsing() {
        let cmd = parse(&[
            "--no-interactive",
            "logs",
            "--path",
            "/project",
            "--json",
            "--follow",
            "--tail",
            "200",
            "--",
            "web",
        ]);
        assert!(cmd.flag("no-interactive") && cmd.flag("json") && cmd.flag("follow"));
        assert_eq!(cmd.value("path"), Some("/project"));
        assert_eq!(cmd.value("tail"), Some("200"));
        assert_eq!(cmd.value("@service"), Some("web"));
        let nested = parse(&[
            "config",
            "get",
            "runtime.engine",
            "--global",
            "--no-interactive",
        ]);
        assert_eq!(nested.path, "config get");
        assert!(nested.flag("no-interactive") && nested.flag("global"));
        assert_eq!(nested.value("@key"), Some("runtime.engine"));
    }

    #[test]
    fn flags_after_the_child_are_data() {
        let cmd = parse(&[
            "exec",
            "db",
            "--branch",
            "b",
            "printf",
            "--help",
            "--",
            "--version",
            "--json",
        ]);
        assert_eq!(cmd.value("branch"), Some("b"));
        assert_eq!(cmd.value("@service"), Some("db"));
        assert_eq!(
            cmd.values("@cmd").collect::<Vec<_>>(),
            ["printf", "--help", "--", "--version", "--json"]
        );
        for flag in ["help", "version", "json"] {
            assert!(!cmd.flag(flag));
        }
        let cmd = parse(&["run", "db", "--", "--help", "--", "-v"]);
        assert_eq!(
            cmd.values("@cmd").collect::<Vec<_>>(),
            ["--help", "--", "-v"]
        );
    }

    #[test]
    fn expanded_help_only_uses_all_on_the_root_command() {
        let render = |args: &[&str]| {
            let argv = args.iter().map(OsString::from).collect::<Vec<_>>();
            let Some(Parsed::Command(cmd)) = CLI.interpret(&argv) else {
                panic!("expected help for {args:?}");
            };
            CLI.help(&cmd, "hack").unwrap()
        };
        let expanded = render(&["help", "--all"]);
        let ordinary = render(&["--help"]);
        assert_ne!(expanded, ordinary);
        for args in [["--help", "--all"], ["--all", "-h"]] {
            assert_eq!(render(&args), expanded);
        }
        assert_eq!(render(&["--help", "--", "--all"]), ordinary);
        assert_eq!(
            render(&["--all", "exec", "--help"]),
            render(&["help", "exec"])
        );
    }

    #[test]
    fn help_does_not_need_arguments() {
        let cmd = parse(&["files", "cat", "--help"]);
        assert!(cmd.missing_required.is_some() && cmd.flag("help"));
        assert!(
            CLI.help(&cmd, "hack-next")
                .unwrap()
                .contains("hack-next files cat")
        );
        assert_eq!(
            CLI.help(&cmd, "hack"),
            CLI.help(&parse(&["help", "files", "cat"]), "hack")
        );
        assert_ne!(
            CLI.help(&parse(&["help", "--all"]), "hack"),
            CLI.help(&parse(&["help"]), "hack")
        );
    }
}
