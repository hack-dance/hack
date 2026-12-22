//! The projects schema uses Unix seconds for timestamps. It also includes
//! sessions by directory, even if their names have no project prefix.
use crate::{
    process::{self, Task},
    settings,
};
use serde::Serialize;
use std::{
    io,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
    time::Duration,
};

const SEP: &str = "|||HACK_SESSION_FIELD|||";

#[derive(Serialize, Clone)]
pub(super) struct Session {
    name: String,
    backend: &'static str,
    source: &'static str,
    attached: bool,
    path: Option<String>,
    windows: Option<i64>,
    created_at: Option<i64>,
}

pub(super) struct Seen {
    session: Session,
    directory: Option<PathBuf>,
    tokens: [String; 2],
}

fn token(raw: &str) -> String {
    let mut result = String::new();
    for ch in settings::trim(raw).to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            result.push(ch);
        } else if !result.ends_with('-') {
            result.push('-');
        }
    }
    result
}

fn canonical(path: &str) -> Option<PathBuf> {
    let root = std::path::absolute(path).ok()?;
    Some(root.canonicalize().unwrap_or(root))
}

fn number(raw: &str) -> Option<i64> {
    let value = settings::trim(raw);
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    let n = digits.bytes().take_while(u8::is_ascii_digit).count();
    value[..value.len() - digits.len() + n].parse().ok()
}

fn parse(line: &str) -> Option<Seen> {
    let line = settings::trim(line);
    let fields: Vec<_> = line.split(SEP).collect();
    let fields = if fields.len() == 5 {
        fields
    } else {
        line.split('\t').collect()
    };
    let [name, attached, path, windows, created] = *fields.as_slice() else {
        return None;
    };
    if name.is_empty() {
        return None;
    }
    let path = (!path.is_empty()).then_some(path);
    let (name, created) = crate::session::logical_name(name, created);
    let legacy = name.split(':').next().unwrap_or_default();
    Some(Seen {
        directory: path.and_then(canonical),
        tokens: [token(legacy.split("--").next()?), token(legacy)],
        session: Session {
            name: name.to_owned(),
            backend: "tmux",
            source: "external",
            attached: attached == "1",
            path: path.map(str::to_owned),
            windows: number(windows),
            created_at: number(created),
        },
    })
}

pub(super) fn collect(name: &str, root: &Path, all: &[Seen]) -> Vec<Session> {
    let key = token(name);
    let mut out = Vec::new();
    for seen in all {
        let session = &seen.session;
        let hack = !key.is_empty()
            && (seen.tokens.contains(&key)
                || session
                    .name
                    .strip_prefix(name)
                    .is_some_and(|s| s.is_empty() || s.starts_with("--") || s.starts_with(':')));
        if hack || seen.directory.as_ref().is_some_and(|p| p.starts_with(root)) {
            out.push(Session {
                source: if hack { "hack" } else { "external" },
                ..session.clone()
            });
        }
    }
    out.sort_by(|a, b| {
        (a.source != "hack")
            .cmp(&(b.source != "hack"))
            .then_with(|| crate::output::locale_cmp(&a.name, &b.name))
    });
    out
}

pub(super) fn read(
    signal: &AtomicUsize,
    home: Option<&Path>,
    forced: Option<&'static str>,
) -> io::Result<Vec<Seen>> {
    if std::env::var_os("PATH").is_none_or(|v| v.is_empty()) {
        return Ok(Vec::new());
    }
    let format = [
        "#{session_name}",
        "#{session_attached}",
        "#{session_path}",
        "#{session_windows}",
        "#{session_created}:#{@hack-workspace-name}",
    ]
    .join(SEP);
    let mut client = process::tool("tmux");
    if let Some(home) = home {
        client
            .env("HACK_HOME", home)
            .env_remove("HACK_GLOBAL_CONFIG_PATH");
    }
    if let Some(engine) = forced {
        client.env("HACK_RUNTIME_BACKEND", engine);
        if engine == "compose" {
            client
                .env_remove("HACK_NATIVE_HOME")
                .env_remove("HACK_NATIVE_BINARY");
        } else if let Some(native) = std::env::var_os("HACK_CANDIDATE_NATIVE_HOME") {
            client.env("HACK_NATIVE_HOME", native);
        }
    }
    match Task::capture(
        client.args(["list-sessions", "-F", &format]),
        &[],
        signal,
        Duration::from_secs(15),
    ) {
        Ok(out) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(parse)
            .collect()),
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Err(err),
        _ => Ok(Vec::new()),
    }
}

/// Metadata lists only named sessions. Its nested mux schema uses ISO
/// timestamps, while the main listing uses seconds.
pub(super) fn metadata(name: &str, all: &[Seen]) -> serde_json::Value {
    let mut sessions = all
        .iter()
        .map(|x| &x.session)
        .filter(|s| s.name.split("--").next() == Some(name))
        .collect::<Vec<_>>();
    sessions.sort_by(|a, b| crate::output::locale_cmp(&a.name, &b.name));
    let rows=sessions.into_iter().map(|s|{
        let created=s.created_at.and_then(|value|time::OffsetDateTime::from_unix_timestamp(value).ok()).map(crate::output::timestamp);
        serde_json::json!({"name":s.name,"backend":s.backend,"path":s.path,"attached":s.attached,"windows":s.windows,"createdAt":created})
    }).collect::<Vec<_>>();
    serde_json::json!({"sessions":rows})
}
