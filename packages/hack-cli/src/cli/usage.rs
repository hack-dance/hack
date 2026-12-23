//! Diagnostic pass for an argv that Clap could not parse. Use the same
//! catalog as the dispatcher. The reference accepts long options from the
//! entire catalog first, then checks the selected command's narrower set.
//! No error includes positional arguments, option values or a child argv.
use super::{CLI, Invocation, OptionSpec, Registry, Spec, finite_number};
use std::{collections::HashMap, ffi::OsString, sync::LazyLock};

pub(crate) enum Parsed {
    Command(Invocation),
    Usage {
        command: Invocation,
        json: bool,
        message: String,
    },
}

#[derive(Clone, Copy)]
struct Definition {
    name: &'static str,
    short: Option<char>,
    flag: bool,
    default: bool,
}
impl From<&'static OptionSpec<'static>> for Definition {
    fn from(opt: &'static OptionSpec<'static>) -> Self {
        Self {
            name: opt.long,
            short: opt.short,
            flag: opt.flag,
            default: opt.default.is_some(),
        }
    }
}
impl Definition {
    fn consumes(self, next: Option<&OsString>, long: bool) -> bool {
        if self.flag {
            return false;
        }
        if !long || !self.default {
            return true;
        }
        next.and_then(|s| s.to_str()).is_some_and(|s| {
            !s.starts_with('-') && (self.name != "tail" || finite_number(s).is_some())
        })
    }

    fn spelling(self) -> String {
        if let Some(c) = self.short {
            format!("-{c}, --{}", self.name)
        } else {
            format!("--{}", self.name)
        }
    }
    fn argument_error(self, spelling: &str, next: Option<&OsString>) -> Option<String> {
        let Some(value) = next else {
            return Some(format!(
                "Option '{} <value>' argument missing",
                self.spelling()
            ));
        };
        let raw = value.as_encoded_bytes();
        if raw.len() <= 1 || raw[0] != b'-' {
            return None;
        }
        let suffix = if spelling.starts_with("--") {
            String::new()
        } else {
            format!(" or '{spelling}-XYZ'")
        };
        Some(format!(
            "Option '{spelling}' argument is ambiguous.\nDid you forget to specify the option argument for '{spelling}'?\nTo specify an option argument starting with a dash use '--{}=-XYZ'{suffix}.",
            self.name
        ))
    }
}

type Entry = &'static Spec<'static>;
#[derive(Default)]
struct Options {
    long: HashMap<&'static str, Definition>,
    short: HashMap<char, Definition>,
}
fn insert(slot: &mut Definition, next: Definition) {
    // A spelling used for both a flag and a value takes no value until
    // the command is known. The resolved command always wins.
    *slot = if next.flag == slot.flag {
        next
    } else {
        Definition {
            flag: true,
            default: false,
            ..next
        }
    }
}

static ALL: LazyLock<Options> = LazyLock::new(|| {
    fn add(table: &mut Options, commands: &'static [Spec<'static>]) {
        for cmd in commands {
            for opt in &cmd.options {
                let def = Definition::from(opt);
                table
                    .long
                    .entry(opt.long)
                    .and_modify(|v| insert(v, def))
                    .or_insert(def);
                if let Some(short) = opt.short {
                    table
                        .short
                        .entry(short)
                        .and_modify(|v| insert(v, def))
                        .or_insert(def);
                }
            }
            add(table, &cmd.subcommands);
        }
    }
    let mut table = Options::default();
    add(&mut table, &CLI.commands);
    table
});

fn local(scope: Option<Entry>) -> impl Iterator<Item = &'static OptionSpec<'static>> {
    CLI.globals
        .iter()
        .chain(&CLI.builtins)
        .chain(scope.into_iter().flat_map(|c| &c.options))
}
fn long_option(scope: Option<Entry>, name: &str) -> Option<Definition> {
    local(scope)
        .find(|s| s.long == name)
        .map(Definition::from)
        .or_else(|| {
            let mut opt = *ALL.long.get(name)?;
            opt.short = None;
            Some(opt)
        })
}
fn short_option(scope: Option<Entry>, c: char) -> Option<Definition> {
    local(scope)
        .find(|s| s.short == Some(c))
        .map(Definition::from)
}

#[derive(Default)]
struct Path {
    spec: Option<Entry>,
    indices: Vec<usize>,
    end: usize,
}
impl Path {
    /// Locate the path and the first argument owned by a child. The
    /// TypeScript scan skips a value even when parsing it will be an error.
    fn scan(argv: &[OsString]) -> Option<Self> {
        let mut result = Self {
            end: argv.iter().position(|s| s == "--").unwrap_or(argv.len()),
            ..Default::default()
        };
        let mut siblings = &CLI.commands[..];
        let mut count = 0;
        let mut i = 0;
        while i < result.end {
            let word = argv[i].to_str()?;
            if word.starts_with('-') && word != "-" {
                let opt = if let Some(name) = word.strip_prefix("--") {
                    long_option(result.spec, name)
                } else if word.len() == 2 {
                    let short = word.chars().nth(1)?;
                    short_option(result.spec, short).or_else(|| ALL.short.get(&short).copied())
                } else {
                    None
                };
                if opt.is_some_and(|o| o.consumes(argv.get(i + 1), word.starts_with("--"))) {
                    i += 1;
                }
            } else if let Some(spec) = siblings.iter().find(|c| c.name == word) {
                result.spec = Some(spec);
                result.indices.push(i);
                siblings = &spec.subcommands;
            } else {
                let Some(start) = result
                    .spec
                    .and_then(|s| s.positionals.iter().position(|p| p.passthrough))
                else {
                    break;
                };
                if count == start {
                    result.end = i;
                    break;
                }
                siblings = &[];
                count += 1;
            }
            i += 1;
        }
        Some(result)
    }
    fn words(&self, argv: &[OsString]) -> Vec<OsString> {
        self.indices.iter().map(|&i| argv[i].clone()).collect()
    }
}

fn unknown(token: &str) -> String {
    if token != "="
        && (token.len() > 128
            || !token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c)))
    {
        return "Unknown option. Use --help to see valid options.".to_owned();
    }
    format!(
        "Unknown option '{token}'. To specify a positional argument starting with a '-', place it at the end of the command after '--', as in '-- \"{token}\""
    )
}

#[derive(Default)]
struct Seen {
    resolved: Path,
    options: Vec<&'static str>,
    args: usize,
    help: bool,
    version: bool,
}
impl Seen {
    fn note(&mut self, opt: Definition) {
        if !self.options.contains(&opt.name) {
            self.options.push(opt.name);
        }
        self.help |= opt.name == "help";
        self.version |= opt.name == "version";
    }

    fn option(
        &mut self,
        spec: Option<Entry>,
        token: &str,
        next: Option<&OsString>,
    ) -> Result<bool, String> {
        if let Some(long) = token.strip_prefix("--") {
            let (name, inline) = long
                .split_once('=')
                .map_or((long, false), |(s, _)| (s, true));
            let Some(opt) = long_option(spec, name) else {
                return Err(if name.is_empty() {
                    unknown("--=")
                } else {
                    unknown(&format!("--{name}"))
                });
            };
            self.note(opt);
            if inline {
                if opt.flag {
                    return Err(format!(
                        "Option '{}' does not take an argument",
                        opt.spelling()
                    ));
                }
                return Ok(false);
            }
            if !opt.consumes(next, true) {
                return Ok(false);
            }
            if let Some(issue) = opt.argument_error(token, next) {
                return Err(issue);
            }
            return Ok(true);
        }
        let mut letters = token[1..].chars().peekable();
        while let Some(letter) = letters.next() {
            let Some(opt) = short_option(spec, letter) else {
                return Err(if token.len() == 2 {
                    unknown(token)
                } else {
                    unknown(&letter.to_string())
                });
            };
            self.note(opt);
            if !opt.flag {
                if letters.peek().is_some() {
                    return Ok(false);
                }
                if let Some(issue) = opt.argument_error(&format!("-{letter}"), next) {
                    return Err(issue);
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    // The option table comes from the first scan, but command resolution
    // uses only parsed positionals. A short cluster like "-dp up" consumes
    // "up" as a path value even when the first scan saw a command there.
    fn positional(&mut self, index: usize, value: &OsString) {
        let commands = self.resolved.spec.map_or(&CLI.commands, |s| &s.subcommands);
        if self.args == 0
            && let Some(cmd) = commands.iter().find(|s| value == s.name)
        {
            self.resolved.spec = Some(cmd);
            self.resolved.indices.push(index);
        } else {
            self.args += 1;
        }
    }

    fn read(path: &Path, argv: &[OsString]) -> Option<Result<Self, String>> {
        let mut seen = Self::default();
        let mut i = 0;
        while i < path.end {
            let word = argv[i].to_str()?;
            if word.starts_with('-') && word != "-" {
                match seen.option(path.spec, word, argv.get(i + 1)) {
                    Err(message) => return Some(Err(message)),
                    Ok(skip) => i += usize::from(skip),
                }
            } else {
                seen.positional(i, &argv[i]);
            }
            i += 1;
        }
        let tail = &argv[path.end..];
        let start = path.end + usize::from(tail.first().is_some_and(|v| v == "--"));
        for (i, value) in argv.iter().enumerate().skip(start) {
            seen.positional(i, value);
        }
        Some(Ok(seen))
    }

    fn issue(&self, cmd: Entry) -> Option<String> {
        let misplaced: Vec<_> = self
            .options
            .iter()
            .copied()
            .filter(|&name| !local(Some(cmd)).any(|o| o.long == name))
            .collect();
        if !misplaced.is_empty() {
            return Some(format!(
                "Option(s) not valid for \"{}\": --{}",
                cmd.name,
                misplaced.join(", --")
            ));
        }
        if !cmd.handler || cmd.positionals.iter().any(|p| p.multiple) {
            return None;
        }
        if self.args <= cmd.positionals.len() {
            return None;
        }
        let extra = self.args - cmd.positionals.len();
        let hint = match cmd.positionals.last() {
            Some(p) if p.passthrough => format!(
                " <{}> is one argument; quote the whole command, as in \"npm run test\". The arguments",
                p.name
            ),
            _ => " They".to_owned(),
        };
        Some(format!(
            "Unexpected arguments: {extra} more than this command accepts.{hint} are not shown because they may contain values."
        ))
    }
}

impl Registry<'static> {
    pub(crate) fn interpret(&self, argv: &[OsString]) -> Option<Parsed> {
        if let Some(cmd) = self.parse(argv) {
            return Some(Parsed::Command(cmd));
        }
        let path = Path::scan(argv)?;
        if path.spec.is_some_and(|s| s.name == "x") {
            return None;
        }
        let mut usage = path.words(argv);
        usage.push(OsString::from("--help"));
        let json = argv[..path.end].iter().any(|s| s == "--json");
        let reject = |message| {
            Some(Parsed::Usage {
                command: self.parse(&usage)?,
                json,
                message,
            })
        };
        let seen = match Seen::read(&path, argv)? {
            Ok(seen) => seen,
            Err(message) => return reject(message),
        };
        let path = &seen.resolved;
        let mut words = path.words(argv);
        if seen.version || seen.help {
            if seen.version {
                words.push("--version".into());
            } else if path.spec.is_none() && seen.options.contains(&"all") {
                // The root has no --all flag. Use the existing help command
                // without making --all a global option on other commands.
                words.extend(["help", "--all"].map(OsString::from));
            } else {
                words.push("--help".into());
            }
            return self.parse(&words).map(Parsed::Command);
        }
        let Some(cmd) = path.spec else {
            return self.parse(&[]).map(Parsed::Command);
        };
        if let Some(message) = seen.issue(cmd) {
            return reject(message);
        }
        if !cmd.handler {
            return self.parse(&words).map(Parsed::Command);
        }
        // Options before a command name are legal in the reference. Only
        // move path tokens, never child arguments. Clap still has to accept
        // the complete argument list before dispatch.
        if path.indices.iter().copied().eq(0..path.indices.len()) {
            return None;
        }
        words.extend(
            argv.iter()
                .enumerate()
                .filter(|(i, _)| !path.indices.contains(i))
                .map(|(_, v)| v.clone()),
        );
        self.parse(&words).map(Parsed::Command)
    }
}
