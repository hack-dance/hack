//! Only the tmux client belongs to this command. A timeout never proves
//! absence or permits a second mutation against a possibly different server.
use crate::{
    process::{self, Task},
    settings,
};
use std::{
    env, io,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

const LIST: &str = "#{session_name}\t#{session_attached}\t#{session_path}\t#{session_windows}\t#{session_created}:#{@hack-workspace-name}:#{session_id}:#{pid}";
pub const PANES: &str = "#{session_name}:#{window_index}.#{pane_index}\t#{pane_active}\t#{window_index}\t#{window_name}\t#{pane_index}\t#{pane_current_command}\t#{pane_current_path}";
pub const TARGET: &str = "#{session_name}:#{window_index}.#{pane_index}";

#[derive(Debug, PartialEq)]
pub struct Workspace {
    pub name: String,
    pub actual: String,
    pub attached: bool,
    pub path: String,
    created: String,
}

/// tmux replaces periods with underscores. Only a name saved by the
/// creating command that still matches this session can restore that spelling.
pub(crate) fn logical_name<'a>(actual: &'a str, timestamp: &'a str) -> (&'a str, &'a str) {
    let Some((created, original)) = timestamp.split_once(':') else {
        return (actual, timestamp);
    };
    let original = original.split(':').next().unwrap_or_default();
    let name = if original.contains('.') && super::literal(original) && physical(original) == actual
    {
        original
    } else {
        actual
    };
    (name, created)
}

/// Older tmux releases translate dots, newer ones accept literal dots.
/// Select an identical storage name on both. Only a matching marker may
/// map it back to a logical workspace.
pub(super) fn physical(name: &str) -> String {
    name.replace('.', "_")
}

pub(super) fn exact(actual: &str) -> String {
    if actual.contains('.') {
        format!("={actual}:")
    } else {
        format!("={actual}")
    }
}

pub fn listing(output: &str) -> Vec<Workspace> {
    output
        .lines()
        .filter_map(|row| {
            // Split the numeric tail from the right. A path may contain tabs.
            let (name, rest) = row.split_once('\t')?;
            let (attached, rest) = rest.split_once('\t')?;
            let (rest, created) = rest.rsplit_once('\t')?;
            let identity = created.to_owned();
            let actual = name.to_owned();
            let (name, created) = logical_name(name, created);
            let (path, windows) = rest.rsplit_once('\t')?;
            if name.is_empty()
                || ![attached, created, windows]
                    .iter()
                    .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            {
                return None;
            }
            Some(Workspace {
                actual,
                name: name.to_owned(),
                attached: attached == "1",
                path: path.into(),
                created: identity,
            })
        })
        .collect()
}

pub struct Mux<'a> {
    pub signal: &'a AtomicUsize,
    pub home: Option<PathBuf>,
    native: Option<PathBuf>,
    limit: Duration,
}

pub(crate) fn quote(word: &str, buffer: &mut String) {
    buffer.push('"');
    for c in word.chars() {
        match c {
            '\\' | '"' | '$' => {
                buffer.push('\\');
                buffer.push(c);
            }
            '\n' => buffer.push_str("\\n"),
            '\t' => buffer.push_str("\\t"),
            '\r' => buffer.push_str("\\r"),
            _ => buffer.push(c),
        }
    }
    buffer.push('"');
}

fn timeout(args: &[&str]) -> io::Error {
    // The first argument is a fixed verb or -u, never the target or input.
    let verb = args.first().copied().unwrap_or_default();
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("tmux {verb} did not finish in time and was stopped; its outcome is unknown."),
    )
}

impl<'a> Mux<'a> {
    pub fn new(home: Option<PathBuf>, signal: &'a AtomicUsize) -> Option<Self> {
        let native = if settings::pending_candidate() {
            Some(
                env::var_os("HACK_CANDIDATE_NATIVE_HOME")
                    .map(PathBuf::from)
                    .or_else(settings::native_home)?,
            )
        } else {
            None
        };
        let raw = settings::var("HACK_MUX_COMMAND_TIMEOUT_MS")?;
        let limit = match raw.parse::<u64>() {
            Ok(0) => 15_000,
            Ok(n) if n <= i32::MAX as u64 => n,
            _ if raw.is_empty() => 15_000,
            _ => return None,
        };
        Some(Self {
            signal,
            home,
            native,
            limit: Duration::from_millis(limit),
        })
    }

    pub fn attach(&self, name: &str) -> io::Result<std::process::ExitCode> {
        use std::os::unix::process::CommandExt;
        let target = exact(name);
        let mut command = self.command();
        if env::var_os("TMUX").is_some_and(|v| !v.is_empty()) {
            command.arg("switch-client");
        } else {
            command.args(["attach", "-d"]);
        }
        if self.signal.load(Ordering::Relaxed) != 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        // The interactive client owns the terminal, signals and exit
        // status. Never fall through to a second attach after exec.
        let _ = command.args(["-t", &target]).exec();
        super::error(false, "Could not attach to the workspace.")
    }

    fn command(&self) -> Command {
        let mut cmd = process::tool("tmux");
        if let Some(home) = &self.home {
            cmd.env("HACK_HOME", home)
                .env_remove("HACK_GLOBAL_CONFIG_PATH");
        }
        if let Some(native) = &self.native {
            cmd.env("HACK_NATIVE_HOME", native)
                .env("HACK_RUNTIME_BACKEND", "native");
        }
        cmd
    }

    pub fn request(&self, args: &[&str]) -> io::Result<Output> {
        self.client(args, &[])
    }

    /// The command is a single quoted argument on the client's standard
    /// input. Never include a parser diagnostic that might quote its input.
    pub fn source(&self, words: &[&str]) -> io::Result<bool> {
        let mut input = String::new();
        for (index, word) in words.iter().enumerate() {
            if !input.is_empty() {
                input.push(' ');
            }
            if index == 3 && words.starts_with(&["new-session", "-d", "-s"]) {
                quote(&physical(word), &mut input);
            } else {
                quote(word, &mut input);
            }
        }

        // Both operations must belong to one tmux command sequence. A
        // duplicate new-session error skips the option on the old session.
        if let ["new-session", "-d", "-s", name, ..] = words
            && name.contains('.')
        {
            input.push_str(" ; set-option -t ");
            quote(&format!("={}:", physical(name)), &mut input);
            input.push_str(" @hack-workspace-name ");
            quote(name, &mut input);
        }
        input.push('\n');
        let out = self.client(
            &["-u", "start-server", ";", "source-file", "-"],
            input.as_bytes(),
        )?;
        Ok(out.status.success())
    }

    fn client(&self, args: &[&str], input: &[u8]) -> io::Result<Output> {
        let result = Task::capture(self.command().args(args), input, self.signal, self.limit)
            .map_err(|e| {
                if e.kind() == io::ErrorKind::TimedOut {
                    timeout(args)
                } else {
                    e
                }
            })?;
        if self.signal.load(Ordering::Relaxed) != 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if result.status.code() == Some(124) {
            return Err(timeout(args));
        }
        Ok(result)
    }

    pub fn sessions(&self) -> io::Result<Vec<Workspace>> {
        // Force UTF-8 even in a C locale so tmux does not turn tabs into '_'.
        if env::var_os("PATH").is_none_or(|v| v.is_empty()) {
            return Ok(Vec::new());
        }
        match self.request(&["-u", "list-sessions", "-F", LIST]) {
            Ok(out) if out.status.success() => {
                let rows = listing(&String::from_utf8_lossy(&out.stdout));
                let mut unique = std::collections::HashSet::new();
                if rows.iter().any(|w| !unique.insert(&w.name)) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Multiple tmux sessions have the same workspace name.",
                    ));
                }
                Ok(rows)
            }
            Ok(_) => Ok(Vec::new()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_matching_workspace_metadata_restores_dots() {
        let rows = listing(
            "demo_env-qa\t0\t/tmp/one\t1\t101:demo.env-qa\nunrelated\t0\t/tmp/two\t1\t102:demo.env-qa\nweb_service\t0\t/tmp/three\t1\t103:\n",
        );
        assert_eq!(
            rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["demo.env-qa", "unrelated", "web_service"]
        );
    }

    #[test]
    fn tabs_in_paths_and_malformed_rows_are_never_workspace_ids() {
        let rows = listing(
            "alpha\t1\t/tmp/x\ty\t2\t1000\r\nbad\t0\t3\t4\nmissing\t1\t\t1\t\ntail\t1\t\twrong\t8\nfake_1_path_2_1000\nbeta\t2\t\t0\t10\n",
        );
        assert_eq!(
            rows,
            [
                Workspace {
                    name: "alpha".into(),
                    actual: "alpha".into(),
                    attached: true,
                    path: "/tmp/x\ty".into(),
                    created: "1000".into(),
                },
                Workspace {
                    name: "beta".into(),
                    actual: "beta".into(),
                    attached: false,
                    path: String::new(),
                    created: "10".into(),
                }
            ]
        );
    }
}
