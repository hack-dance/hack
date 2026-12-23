//! Resolve a command's complete set before handing any values to a consumer.
//! Cache only in this call. References, answers and program diagnostics are private.
mod layout;
use super::reference;
use crate::{
    host::Program,
    output,
    process::{self, check},
};
use indexmap::IndexMap;
use std::{
    collections::BTreeMap,
    env, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[derive(Clone, Copy)]
enum Failure {
    Layout,
    Missing,
    Timeout,
    TooLarge,
    Malformed,
    Failed,
    Unknown,
    Many,
}
impl Failure {
    fn reason(self) -> &'static str {
        match self {
            Self::Layout => {
                "Hack could not read the layout of the git repository this project is in, so it cannot rule out a provider program that the repository supplies. No provider program was run"
            }
            Self::Missing => {
                "its program was not found. For 1Password, install the `op` command line tool, or set HACK_OP_PATH to its absolute path"
            }
            Self::Timeout => {
                "it did not answer in time. If it is waiting for an approval or a sign-in, give that and run the command again"
            }
            Self::TooLarge => "the value it returned is larger than 64 KiB",
            Self::Malformed => "the value it returned is not text Hack can pass on",
            Self::Failed => {
                "it did not return the value. Check that you are signed in, that the item exists and that you may read it. A provider program inside this project or its repository is never run"
            }
            Self::Unknown => "this version of Hack has no provider with that name",
            Self::Many => "one command can resolve at most 64 different references",
        }
    }
}

fn find(project: &Path) -> Result<PathBuf, Failure> {
    let forbidden = layout::forbidden(project).ok_or(Failure::Layout)?;
    let candidates = if let Some(name) = env::var_os("HACK_OP_PATH") {
        let path = PathBuf::from(name);
        if !path.is_absolute() {
            return Err(Failure::Failed);
        }
        vec![path]
    } else {
        env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .filter(|p| p.is_absolute())
            .map(|p| p.join("op"))
            .collect()
    };
    for path in candidates {
        if let Some(program) = Program::canonical(&path) {
            if forbidden.iter().any(|root| program.starts_with(root)) {
                return Err(Failure::Failed);
            }
            return Ok(program);
        }
    }
    Err(Failure::Missing)
}

fn read(
    program: &Path,
    reference: &str,
    signal: &AtomicUsize,
    deadline: Instant,
) -> Result<Zeroizing<String>, Failure> {
    let mut cmd = process::tool(program.to_str().ok_or(Failure::Failed)?);
    cmd.current_dir("/")
        .args(["read", "--no-newline", "--", reference]);
    for key in [
        "SHELLOPTS",
        "BASHOPTS",
        "BASH_ENV",
        "ENV",
        "BASH_XTRACEFD",
        "PS4",
        "IFS",
        "CDPATH",
        "POSIXLY_CORRECT",
    ] {
        cmd.env_remove(key);
    }
    for (key, value) in env::vars_os() {
        if key.as_bytes().starts_with(b"BASH_FUNC_")
            || key.as_bytes().starts_with(b"__BASH_FUNC<")
            || value.as_bytes().starts_with(b"() {")
        {
            cmd.env_remove(key);
        }
    }
    let bytes =
        check::read_private(&cmd, signal, deadline, 65_536).map_err(|e| match e.kind() {
            io::ErrorKind::FileTooLarge => Failure::TooLarge,
            io::ErrorKind::TimedOut => Failure::Timeout,
            _ => Failure::Failed,
        })?;
    if bytes.contains(&0) {
        return Err(Failure::Malformed);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| Failure::Malformed)?;
    Ok(Zeroizing::new(text.to_owned()))
}

pub(super) type Values = BTreeMap<String, Zeroizing<String>>;
pub(super) fn resolve<'a>(
    project: &Path,
    entries: impl IntoIterator<Item = (&'a str, &'a str)>,
    signal: &AtomicUsize,
) -> Result<Values, String> {
    let mut selected = IndexMap::<&str, Vec<&str>>::new();
    for (key, reference) in entries {
        selected.entry(reference).or_default().push(key);
    }
    let mut values = Values::new();
    let Some((&first, _)) = selected.first() else {
        return Ok(values);
    };
    let error = |input: &str, reason: Failure| {
        let provider = reference::provider(input).unwrap_or("unknown");
        let mut names = if matches!(reason, Failure::Layout) {
            selected.values().flatten().copied().collect()
        } else {
            selected[input].clone()
        };
        names.sort_by(|a, b| output::locale_cmp(a, b));
        names.dedup();
        format!(
            "Could not get {} from the external secret source \"{provider}\": {}. No value was handed to any process.",
            names.join(", "),
            reason.reason()
        )
    };
    let program = find(project);
    if matches!(program, Err(Failure::Layout)) {
        return Err(error(first, Failure::Layout));
    }
    if selected.len() > 64 {
        return Err(error(first, Failure::Many));
    }
    for name in selected.keys() {
        if reference::provider(name) != Some("op") {
            return Err(error(name, Failure::Unknown));
        }
        if reference::validate(name).is_err() {
            return Err(error(name, Failure::Failed));
        }
    }
    let program = program.map_err(|e| error(first, e))?;
    let end = Instant::now() + Duration::from_secs(60);
    for name in selected.keys() {
        if signal.load(Ordering::Relaxed) != 0 || find(project).ok().as_ref() != Some(&program) {
            return Err(error(name, Failure::Failed));
        }
        let deadline = end.min(Instant::now() + Duration::from_secs(10));
        let value = read(&program, name, signal, deadline).map_err(|e| error(name, e))?;
        if Instant::now() >= deadline {
            return Err(error(name, Failure::Timeout));
        }
        values.insert((*name).to_owned(), value);
    }
    Ok(values)
}

/// A cancelled provider has already been reaped. Preserve the command's
/// signal termination contract after dropping any unconsumed answers.
pub(super) fn cancelled(signal: &AtomicUsize) -> Option<ExitCode> {
    let code = process::interrupted_exit(signal)?;
    let seen = signal.load(Ordering::Relaxed) as i32;
    if matches!(seen, libc::SIGINT | libc::SIGTERM) {
        let _ = signal_hook::low_level::emulate_default_handler(seen);
    }
    Some(code)
}

pub(super) fn controls<'a>(keys: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut keys = keys
        .filter(|key| {
            ["DOCKER_", "COMPOSE_", "BUILDKIT_", "BUILDX_", "HACK_"]
                .iter()
                .any(|prefix| key.starts_with(prefix))
        })
        .collect::<Vec<_>>();
    if keys.is_empty() {
        return None;
    }
    keys.sort_by(|a, b| output::locale_cmp(a, b));
    keys.dedup();
    Some(format!(
        "Refusing to resolve {}: a variable whose name starts with DOCKER_, COMPOSE_, BUILDKIT_, BUILDX_ or HACK_ is a setting for those tools, and an external secret reference may not supply one. Store it as an ordinary value, or give the secret another name. No provider was contacted and nothing was started.",
        keys.join(", ")
    ))
}
