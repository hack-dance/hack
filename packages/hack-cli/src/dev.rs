//! Run a checked-in dev declaration from its own directory. Discovery stops
//! at the Git root, or the selected directory if Git cannot attest a root.
use crate::{
    cli::Invocation,
    host::Program,
    inputs::identity,
    output,
    process::{self, Inherited, QuitSignals, Task, interrupted_exit},
    worktree,
};
use hack_config_compiler::MAX_INPUT_BYTES;
use serde::Deserialize;
use std::{
    fs::{Metadata, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::AtomicUsize,
    time::Duration,
};

const ACCESS: &str = "Cannot safely open or read .hack/dev.json.";
const MISSING: &str =
    "No .hack/dev.json found in this repository. Declare a side-by-side dev command first.";
const INVALID: &str = "Invalid .hack/dev.json: expected version 1 and a nonempty command array.";
const SPAWN: &str =
    "Cannot start the declared dev command. Check its executable and working directory.";

#[derive(Deserialize)]
struct Declaration {
    version: u8,
    command: Vec<String>,
}

fn owner() -> u32 {
    // SAFETY: getuid has no arguments.
    unsafe { libc::getuid() }
}

fn boundary(start: &Path, signal: &AtomicUsize) -> Option<PathBuf> {
    let mut cmd = worktree::inspection(
        start,
        &["-c", "core.fsmonitor=false", "rev-parse", "--show-toplevel"],
    );
    let reply = Task::inspect(&mut cmd, signal, Duration::from_secs(3))?;
    let name = std::str::from_utf8(&reply).ok()?.strip_suffix('\n')?;
    let root = Path::new(name).canonicalize().ok()?;
    (start.starts_with(&root) && root.metadata().ok()?.uid() == owner()).then_some(root)
}

fn mode(path: &Path, m: &Metadata) -> String {
    format!(
        "{} (mode {:o}). For your own group-writable paths, use chmod g-w on this path, or create a private checkout with umask 022. Remove other-write access too if present.",
        path.display(),
        m.mode() & 0o7777
    )
}

#[cfg(target_os = "macos")]
fn check_acl(path: &Path, signal: &AtomicUsize) -> Result<(), String> {
    let mut command = std::process::Command::new("/bin/ls");
    command
        .env_clear()
        .env("LC_ALL", "C")
        .args(["-blde", "--"])
        .arg(path);
    if Task::inspect(&mut command, signal, Duration::from_secs(3))
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .is_some_and(|text| !text.trim().is_empty() && crate::inputs::read_only_acl(&text))
    {
        Ok(())
    } else {
        Err(format!(
            "Cannot verify private dev access for {}: extended ACLs must not grant mutation rights. Use a private checkout; no ACLs are changed automatically.",
            path.display()
        ))
    }
}
#[cfg(not(target_os = "macos"))]
fn check_acl(_path: &Path, _signal: &AtomicUsize) -> Result<(), String> {
    Ok(())
}

fn prepare(start: &Path, signal: &AtomicUsize) -> Result<Program, String> {
    let start = start
        .canonicalize()
        .map_err(|_| "Cannot find the selected dev directory. Check --path.")?;
    let boundary = boundary(&start, signal).unwrap_or_else(|| start.clone());
    let root = start
        .ancestors()
        .take_while(|dir| dir.starts_with(&boundary))
        .find(|dir| dir.join(".hack/dev.json").is_file())
        .ok_or(MISSING)?;
    let declared = root.join(".hack/dev.json");
    let path = declared
        .canonicalize()
        .map_err(|_| "Cannot safely open .hack/dev.json.")?;
    if !path.starts_with(&boundary) {
        return Err("The dev declaration must stay inside this repository.".into());
    }

    // Verify both walks. A sticky temp directory can be an ancestor, never
    // a writable launch directory or the declaration's immediate parent.
    let parent = path.parent().ok_or(ACCESS)?;
    let mut checked = Vec::new();
    for dir in root.ancestors().chain(parent.ancestors()) {
        if checked.iter().any(|(p, _)| *p == dir) {
            continue;
        }
        let m = dir.symlink_metadata().map_err(|_| ACCESS)?;
        let sticky = dir != root && dir != parent && m.mode() & 0o1000 != 0;
        if !m.is_dir() || (m.uid() != owner() && m.uid() != 0) || (m.mode() & 0o022 != 0 && !sticky)
        {
            return Err(format!(
                "Dev declaration and launch directories must not be writable or replaceable by other users: {}",
                mode(dir, &m)
            ));
        }
        check_acl(dir, signal)?;
        checked.push((dir, (m.dev(), m.ino(), m.uid(), m.mode())));
    }

    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(&path)
        .map_err(|_| ACCESS)?;
    let before = f.metadata().map_err(|_| ACCESS)?;
    if !before.is_file() || before.uid() != owner() || before.mode() & 0o022 != 0 {
        return Err(format!(
            "The dev declaration must be a current-user-owned file without shared write access: {}",
            mode(&path, &before)
        ));
    }
    check_acl(&path, signal)?;
    let mut bytes = Vec::new();
    f.by_ref()
        .take(MAX_INPUT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ACCESS)?;
    if bytes.len() > MAX_INPUT_BYTES
        || identity(&before) != identity(&f.metadata().map_err(|_| ACCESS)?)
    {
        return Err(ACCESS.into());
    }
    let doc: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|_| "Cannot read .hack/dev.json: expected valid JSON.")?;
    let spec: Declaration = serde_json::from_value(doc).map_err(|_| INVALID)?;
    let (name, args) = spec.command.split_first().ok_or(INVALID)?;
    if spec.version != 1 || name.is_empty() || spec.command.iter().any(|s| s.contains('\0')) {
        return Err(INVALID.into());
    }
    let mut command = process::tool(name);
    if std::env::var("HACK_AUTOSTART_LOGIN").as_deref() == Ok("1") {
        process::restrict_login_git(&mut command);
    }
    command.current_dir(root).args(args);
    let prepared = Program::prepare(&command).ok_or(SPAWN)?;
    if declared.canonicalize().ok().as_ref() != Some(&path)
        || path.symlink_metadata().as_ref().map(identity).ok() != Some(identity(&before))
        || checked.into_iter().any(|(dir, id)| {
            !dir.symlink_metadata()
                .is_ok_and(|m| (m.dev(), m.ino(), m.uid(), m.mode()) == id)
        })
    {
        return Err(ACCESS.into());
    }
    Ok(prepared)
}

pub fn dev(cmd: &Invocation) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["no-interactive", "path"]) {
        return None;
    }
    let signals = QuitSignals::listen().ok()?;
    let events = Inherited::listen().ok()?;
    let program = prepare(
        Path::new(cmd.value("path").filter(|s| !s.is_empty()).unwrap_or(".")),
        &signals.status,
    );
    if let Some(code) = interrupted_exit(&signals.status) {
        return Some(Ok(code));
    }
    let command = match program {
        Ok(program) => program,

        Err(message) => return Some(output::usage(false, "dev", &message)),
    };
    Some(match command.into_command().spawn() {
        Ok(child) => events.wait(child).map(ExitCode::from),
        Err(_) => output::usage(false, "dev", SPAWN),
    })
}
