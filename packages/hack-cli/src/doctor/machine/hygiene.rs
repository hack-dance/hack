//! Inspect metadata even for an inactive store. Never open a key, a
//! store or a staging file. Machine diagnostics cannot perform repairs.
mod repository;
use super::{Audit, binaries::safe_text};
use crate::{config, inputs, secrets::store, settings};
use std::{
    env, fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
    time::{Duration, Instant, SystemTime},
};

const STORE: &str = "an encrypted secret store";
const KEY: &str = "an encrypted store key";
const AGE: Duration = Duration::from_secs(600);

#[derive(Default)]
struct Findings {
    messages: Vec<String>,
    fixable: bool,
    error: bool,
}

fn uid() -> u32 {
    // SAFETY: getuid only returns the process's real user id.
    unsafe { libc::getuid() }
}
fn shown(path: &Path) -> String {
    safe_text(&path.to_string_lossy())
}

impl Findings {
    fn error(&mut self, detail: String) {
        self.error = true;
        self.messages.push(detail);
    }

    fn file(&mut self, path: &Path, holds: &str, signal: &AtomicUsize) -> Option<fs::Metadata> {
        let name = shown(path);
        let entry = match path.symlink_metadata() {
            Ok(m) if m.is_symlink() => {
                self.error(format!("{name} is a symbolic link; Hack refuses to read or write {holds} through a link. Replace it with a regular file."));
                return Some(m);
            }
            Ok(m) => Some(m),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                let code = match e.kind() {
                    io::ErrorKind::PermissionDenied => "EACCES",
                    io::ErrorKind::NotADirectory => "ENOTDIR",
                    _ => "I/O error",
                };
                self.error(format!("{name} could not be inspected ({code}), so Hack cannot tell whether it is private and kept out of git. Make it and its directories readable by your user, then run hack doctor again."));
                return None;
            }
        };
        if let Some(m) = entry.as_ref().filter(|m| m.is_file()) {
            if m.uid() != uid() {
                self.messages.push(format!("{name} holds {holds} but is owned by another user (uid {}); Hack leaves it unchanged.",m.uid()));
            } else if m.mode() & 0o077 != 0 {
                self.messages.push(format!("{name} holds {holds} and is readable or writable by other users (mode {:04o}); --fix sets {:04o}.",m.mode()&0o777,m.mode()&0o700));
                self.fixable = true;
            }
        }
        repository::inspect(self, path, holds, signal);
        entry
    }

    fn pair(&mut self, data: &Path, key: &Path, signal: &AtomicUsize) {
        let store = self.file(data, STORE, signal);
        let key_info = self.file(key, KEY, signal);
        if store.is_some_and(|m| m.is_file() && m.len() > 0)
            && key_info.is_none()
            && inputs::absent(key)
            && !env::var_os("HACK_SECRETS_FILE_KEY")
                .is_some_and(|s| !s.as_encoded_bytes().trim_ascii().is_empty())
        {
            let fallback = cfg!(target_os = "macos")
                && !settings::var("HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK").is_some_and(|s| {
                    matches!(s.to_lowercase().as_str(), "true" | "yes" | "1" | "on")
                });
            let note = if fallback {
                " Hack can read it only if the system keychain still holds its key."
            } else {
                ""
            };
            self.error |= !fallback;
            self.messages.push(format!("Encrypted secret store {}: store present, key missing, cannot be read (no key file at {}; HACK_SECRETS_FILE_KEY is not set).{note} Restore the key file to read it. Hack never deletes a store or a key; remove the store yourself once you no longer need its values.",shown(data),shown(key)));
        }
    }

    fn staging(&mut self, dir: &Path, live: &[&Path], now: SystemTime) {
        let staging = dir.join(".hack-staging");
        for parent in [dir, staging.as_path()] {
            if parent != dir
                && !parent
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_dir() && m.uid() == uid())
            {
                continue;
            }
            for file in filenames(parent) {
                let Some(name) = file
                    .file_name()
                    .and_then(|f| f.to_str())
                    .and_then(staged_target)
                else {
                    continue;
                };
                if parent == dir
                    && !live.iter().skip(1).any(|path| {
                        path.parent() == Some(dir)
                            && name
                                .strip_prefix('.')
                                .is_some_and(|s| path.file_name() == Some(s.as_ref()))
                    })
                {
                    continue;
                }
                if stale(&file, now, false) && !in_use(&file, live) {
                    self.messages.push(format!("{} is a staging copy left by an interrupted Hack write, and may hold secret values; --fix removes it.",shown(&file)));
                    self.fixable = true;
                }
            }
        }
    }

    fn sessions(&mut self, root: &Path, live: &[&Path], now: SystemTime) {
        let Ok(base) = root.canonicalize() else {
            return;
        };
        for file in filenames(&base) {
            if file
                .file_name()
                .is_some_and(|n| n.as_encoded_bytes().starts_with(b"hack-mux-env-"))
                && stale(&file, now, true)
                && !in_use(&file, live)
                && !in_use(&file.join("env.json"), live)
            {
                self.messages.push(format!("{} holds env values staged for a terminal session that never ran (older than 10 minutes); --fix removes it.",shown(&file)));
                self.fixable = true;
            }
        }
    }
    fn result(mut self) -> (&'static str, String) {
        if self.messages.is_empty() {
            return ("ok","Env files, keys and stores are private, ignored by git, and no staging copies are left behind".to_owned());
        }
        if self.fixable {
            self.messages.push("Run 'hack doctor --fix' to tighten modes, add the ignore entries and remove Hack's leftovers; it never deletes a store, a key or a file you wrote.".into());
        }
        (
            if self.error { "error" } else { "warn" },
            self.messages.join("\n"),
        )
    }
}

fn staged_target(s: &str) -> Option<&str> {
    let (name, uuid) = s.strip_suffix(".tmp")?.rsplit_once('.')?;
    (!name.is_empty()
        && uuid.len() == 36
        && uuid.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit() && !b.is_ascii_uppercase(),
        }))
    .then_some(name)
}
fn filenames(dir: &Path) -> Vec<PathBuf> {
    let mut entries = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|f| f.path())
        .collect::<Vec<_>>();
    entries.sort();
    entries
}

fn stale(file: &Path, now: SystemTime, session: bool) -> bool {
    let Ok(m) = file.symlink_metadata() else {
        return false;
    };
    let kind = if session {
        m.is_dir() && m.mode() & 0o077 == 0
    } else {
        m.is_file()
    };
    kind && m.uid() == uid()
        && m.modified()
            .is_ok_and(|time| now.duration_since(time).is_ok_and(|age| age >= AGE))
}

/// Never offer to remove a selected input, even if it has a staging
/// name or resolves to the same file through an alias.
fn in_use(file: &Path, live: &[&Path]) -> bool {
    let canonical = file.canonicalize().ok();
    if [Some(file), canonical.as_deref()]
        .into_iter()
        .flatten()
        .any(|p| p.to_string_lossy().contains(".retired-"))
    {
        return true;
    }
    live.iter().any(|path| {
        if *path == file {
            return true;
        }
        match path.canonicalize() {
            Ok(path) => Some(path.as_path()) == canonical.as_deref() || path == file,
            Err(e) => !matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ),
        }
    })
}

pub(super) fn observe(audit: &mut Audit, global: &Path, signal: &AtomicUsize) {
    let start = Instant::now();
    let mut findings = Findings::default();
    if let Some(Some((data, key))) =
        store::configured_paths(global, None, config::BackendPurpose::InspectFiles)
    {
        findings.pair(&data, &key, signal);
        let now = SystemTime::now();
        let live = [global, data.as_path(), key.as_path()];
        if let Some(dir) = data.parent() {
            findings.staging(dir, &live, now)
        }
        if let Some(dir) = key.parent()
            && Some(dir) != data.parent()
        {
            findings.staging(dir, &live, now)
        }
        findings.sessions(&env::temp_dir(), &live, now);
    } else {
        findings.error("Could not determine the configured encrypted store and key paths.".into());
    }
    let (status, message) = findings.result();
    audit.record("secrets hygiene", start, status, message);
}
