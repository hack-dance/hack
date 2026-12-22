//! Bounded, payload-free mux queries. A session name is a selector, never proof of ownership.
use crate::{host::Program, process::Task};
use std::{
    env,
    process::{Command, Output},
    sync::atomic::AtomicUsize,
    time::Duration,
};

pub(super) fn query(argv: &[&str], signal: &AtomicUsize) -> Option<Output> {
    invoke(argv, &[], signal)
}
fn invoke(argv: &[&str], input: &[u8], signal: &AtomicUsize) -> Option<Output> {
    let mut cmd = Command::new(argv[0]);
    // Without a Unicode locale tmux replaces tabs and non-ASCII bytes with underscores.
    if argv[0] == "tmux" {
        cmd.arg("-u");
    }
    cmd.current_dir(env::current_dir().ok()?)
        .env_clear()
        .args(&argv[1..]);
    for key in [
        "PATH",
        "HOME",
        "TMPDIR",
        "TMUX",
        "TMUX_TMPDIR",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "ZELLIJ_SOCKET_DIR",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let mut program = Program::isolated(&cmd)?;
    Task::capture_bounded(
        &mut program,
        input,
        signal,
        Duration::from_secs(3),
        1024 * 1024,
        1024,
    )
    .ok()
}

const LIST: &str = "#{session_id}\t#{pid}\t#{session_created}\t#{session_windows}\t#{session_name}\t#{session_path}";
const OPTION: &str = "@hack_lifecycle_owner";
const OWNER: &str = "HACK_LIFECYCLE_OWNER_TOKEN";

#[derive(PartialEq)]
pub(crate) struct Session {
    pub id: String,
    server: u32,
    pub created: i64,
    pub count: usize,
    pub path: String,
}

pub(crate) fn lookup(name: &str, signal: &AtomicUsize) -> Option<Option<Session>> {
    let out = query(&["tmux", "list-sessions", "-F", LIST], signal)?;
    if !out.status.success() {
        let error = std::str::from_utf8(&out.stderr).ok()?.trim();
        return (out.status.code() == Some(1)
            && !error.contains(['\r', '\n'])
            && (error.starts_with("no server running on ")
                || (error.starts_with("error connecting to ")
                    && error.ends_with(" (No such file or directory)"))))
        .then_some(None);
    }
    let mut found = None;
    let stdout = std::str::from_utf8(&out.stdout).ok()?;
    if stdout.is_empty() {
        return None;
    }
    for line in stdout.lines() {
        let mut parts = line.splitn(6, '\t');
        let id = parts.next()?;
        id.strip_prefix('$')?.parse::<u32>().ok()?;
        let server = parts.next()?.parse::<u32>().ok()?;
        let created = parts.next()?.parse::<i64>().ok()?.checked_mul(1000)?;
        let count = parts.next()?.parse::<usize>().ok()?;
        let actual = parts.next()?;
        let path = parts.next()?;
        if actual == name {
            if found.is_some() || server < 2 || created < 0 || count == 0 {
                return None;
            }
            found = Some(Session {
                id: id.to_owned(),
                server,
                created,
                count,
                path: path.to_owned(),
            });
        }
    }
    Some(found)
}

impl Session {
    pub(crate) fn token(&self, signal: &AtomicUsize) -> Option<Option<String>> {
        let opt = query(
            &["tmux", "show-options", "-v", "-t", &self.id, OPTION],
            signal,
        )?;
        if opt.status.success() {
            let value = std::str::from_utf8(&opt.stdout).ok()?.trim();
            if !value.is_empty() {
                return Some(Some(value.into()));
            }
        }
        let out = query(&["tmux", "show-environment", "-t", &self.id, OWNER], signal)?;
        if !out.status.success() {
            return Some(None);
        }
        let (key, value) = std::str::from_utf8(&out.stdout)
            .ok()?
            .trim()
            .split_once('=')?;
        (key == OWNER).then(|| Some(value.into()))
    }
    pub(crate) fn windows(&self, signal: &AtomicUsize) -> Option<Vec<String>> {
        let out = query(
            &[
                "tmux",
                "list-windows",
                "-t",
                &self.id,
                "-F",
                "#{window_name}",
            ],
            signal,
        )?;
        if !out.status.success() {
            return None;
        }
        let names: Vec<_> = std::str::from_utf8(&out.stdout)
            .ok()?
            .lines()
            .map(|s| s.trim().to_owned())
            .collect();
        (names.len() == self.count).then_some(names)
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Pane {
    pub id: u32,
    pub pid: u32,
    pub name: String,
}

impl Session {
    pub(super) fn same(&self, other: &Self) -> bool {
        self.id == other.id
            && self.server == other.server
            && self.created == other.created
            && self.path == other.path
    }
    pub(super) fn panes(&self, signal: &AtomicUsize) -> Option<Vec<Pane>> {
        let out = query(
            &[
                "tmux",
                "list-panes",
                "-s",
                "-t",
                &self.id,
                "-F",
                "#{pane_id}\t#{pane_pid}\t#{window_name}",
            ],
            signal,
        )?;
        if !out.status.success() {
            return None;
        }
        std::str::from_utf8(&out.stdout)
            .ok()?
            .lines()
            .map(|row| {
                let mut fields = row.splitn(3, '\t');
                let id = fields.next()?.strip_prefix('%')?.parse::<u32>().ok()?;
                let pid = fields.next()?.parse::<u32>().ok()?;
                let name = fields.next()?.to_owned();
                (pid > 1).then_some(Pane { id, pid, name })
            })
            .collect()
    }
    /// The final check runs on the server in the same command list as the
    /// action. Neither a prefix match nor a new server reusing $0 is enough.
    pub(super) fn owned(
        &self,
        name: &str,
        token: &str,
        pane: Option<&Pane>,
        action: &str,
        signal: &AtomicUsize,
    ) -> Option<()> {
        fn literal(value: &str) -> bool {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        }
        if !literal(token) || !literal(name) {
            return None;
        }
        let template = "#{&&:#{==:#{pid},SERVER},#{&&:#{==:#{session_created},STAMP},#{&&:#{==:#{session_name},NAME},#{==:#{?@hack_lifecycle_owner,#{@hack_lifecycle_owner},#{HACK_LIFECYCLE_OWNER_TOKEN}},TOKEN}}}}";
        let (a, rest) = template.split_once("NAME")?;
        let (b, c) = rest.rsplit_once("TOKEN")?;
        let prefix = a
            .replace("SERVER", &self.server.to_string())
            .replace("STAMP", &(self.created / 1000).to_string());
        let id = &self.id;
        let mut condition = format!("{prefix}{name}{b}{token}{c}");
        let target = if let Some(pane) = pane {
            let matches = "#{==:#{pane_pid},PID}".replace("PID", &pane.pid.to_string());
            condition = ["#{&&:", &condition, ",", &matches, "}"].concat();
            format!("%{}", pane.id)
        } else {
            format!("{id}:")
        };
        let source = format!(
            "if-shell -F -t '{target}' '{condition}' {{ {action} }} {{ display-message -p refused }}\n"
        );
        let out = invoke(&["tmux", "source-file", "-"], source.as_bytes(), signal)?;
        (out.status.success() && out.stdout.is_empty() && out.stderr.is_empty()).then_some(())
    }
}

pub(super) fn command(words: &[&str]) -> String {
    let mut line = String::new();
    for word in words {
        if !line.is_empty() {
            line.push(' ');
        }
        crate::session::mux::quote(word, &mut line);
    }
    line
}

pub(super) fn create(
    name: &str,
    root: &std::path::Path,
    env: &super::managed::Values,
    token: &str,
    signal: &AtomicUsize,
) -> Option<()> {
    let directory = root.to_str()?.replace('#', "##");
    let owner = format!("{OWNER}={token}");
    let mut line = command(&[
        "new-session",
        "-d",
        "-s",
        name,
        "-c",
        &directory,
        "-n",
        "main",
        "-e",
        &owner,
    ]);
    // Use source-file stdin. Never put values on argv or repeat this
    // operation against a session name after a lost creation reply.
    for (key, value) in env {
        if key != OWNER && !crate::process::KEY_MATERIAL.contains(&key.as_str()) {
            line.push_str(" -e ");
            crate::session::mux::quote(&format!("{key}={value}"), &mut line);
        }
    }
    let source = format!("{line}\n");
    let out = invoke(
        &["tmux", "start-server", ";", "source-file", "-"],
        source.as_bytes(),
        signal,
    )?;
    (out.status.success() && out.stdout.is_empty() && out.stderr.is_empty()).then_some(())
}
