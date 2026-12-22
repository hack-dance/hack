//! File pins are evidence about tracked repository inputs. Check every
//! path and the entire index selection before reading any file content.
use super::{Defer, Read, Refusal, Value, Yaml, hash, recipe::Pin};
use crate::{process, worktree};
use hack_runtime_core::canonical_digest::canonical_json;
use serde::Serialize;
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read as _},
    os::unix::{
        fs::MetadataExt,
        io::{AsRawFd, FromRawFd},
    },
    path::Path,
    sync::atomic::AtomicUsize,
};

const FILE_LIMIT: u64 = 1024 * 1024;
const INVALID: &str = "input_path_invalid";
const MISSING: &str = "input_missing";

#[derive(Serialize)]
pub(super) struct Stale {
    inputs: Vec<Mismatch>,
    definition_sha256: Option<String>,
}

#[derive(Serialize)]
struct Mismatch {
    index: usize,
    observed_sha256: String,
}

pub(super) fn safe(path: &str) -> bool {
    if !path.is_ascii() || path.contains('\\') {
        return false;
    }
    let folded = path.to_ascii_lowercase();
    let mut parent = "";
    for name in folded.split('/') {
        if matches!(name, "" | "." | ".." | ".git") {
            return false;
        }
        if matches!(parent, ".hack" | ".dev")
            && (matches!(
                name,
                ".internal"
                    | ".branch"
                    | ".env"
                    | ".env.state.json"
                    | "hack.env.local.yaml"
                    | "tickets"
            ) || name
                .strip_prefix("hack.env.")
                .and_then(|n| n.strip_suffix(".local.yaml"))
                .is_some_and(|n| !n.is_empty()))
        {
            return false;
        }
        parent = name;
    }
    !matches!(
        parent,
        ".hack.secret.key" | ".hack-secrets-file.key" | ".hack-secrets.enc.json" | ".env"
    ) && !parent.starts_with(".env.")
        && ![".key", ".pem", ".p8", ".p12", ".pfx"]
            .iter()
            .any(|ext| parent.ends_with(ext))
}

/// A directory rename between ls-files and opening a pin must not redirect
/// the read outside the checkout. Walk one component per held descriptor.
fn open(root: &Path, path: &str) -> io::Result<File> {
    let mut parent = File::open(root)?;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        let name = CString::new(part)?;
        let mut flags =
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NOCTTY;
        if parts.peek().is_some() {
            flags |= libc::O_DIRECTORY
        }
        // SAFETY: the live parent and NUL-terminated component outlive the
        // read-only call. A successful call transfers a new fd to File.
        let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor is fresh and has exactly one owner.
        parent = unsafe { File::from_raw_fd(fd) };
    }
    Ok(parent)
}

fn stamp(m: &fs::Metadata) -> (u64, u64, u64, i64, i64) {
    (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec())
}

// The runtime encoder and the task protocol agree on safe integers and
// BMP keys. Other numbers or UTF-16 key order need the full serializer.
fn common(value: &Value, depth: usize) -> bool {
    depth <= 64
        && match value {
            Value::Number(v) => v
                .as_f64()
                .is_some_and(|n| n.fract() == 0. && n.abs() <= 9_007_199_254_740_991.),
            Value::Array(a) => a.iter().all(|item| common(item, depth + 1)),
            Value::Object(m) => m
                .iter()
                .all(|(key, v)| key.chars().all(|c| c.len_utf16() == 1) && common(v, depth + 1)),
            _ => true,
        }
}

fn canonical(value: &Value) -> Read<String> {
    if !common(value, 0) {
        return Err(Defer);
    }
    Ok(hash(&canonical_json(value).map_err(|_| Defer)?))
}

fn observed(pin: &Pin, bytes: &[u8]) -> Read<Option<String>> {
    let Some(ptr) = &pin.pointer else {
        return Ok(Some(hash(bytes)));
    };
    let raw = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let data: Value = serde_json::from_slice(raw).map_err(|_| Defer)?;
    data.pointer(ptr).map(canonical).transpose()
}

pub(super) struct Reader<'a> {
    root: &'a Path,
    signal: &'a AtomicUsize,
    remaining: u64,
}

impl<'a> Reader<'a> {
    pub fn new(root: &'a Path, signal: &'a AtomicUsize) -> Self {
        Self {
            root,
            signal,
            remaining: 16 * FILE_LIMIT,
        }
    }

    pub fn check(&mut self, pins: &[Pin], service: &Yaml, expected: &str) -> Read<Option<Refusal>> {
        let paths = pins.iter().map(|pin| pin.path.as_str()).collect::<Vec<_>>();
        let mut files = Vec::with_capacity(paths.len());
        for path in &paths {
            let full = self.root.join(path);
            let parent = full.parent().ok_or(Defer)?;
            match parent.canonicalize() {
                Ok(dir) if dir == parent => (),
                Ok(dir) if !dir.starts_with(self.root) => return Ok(Some(Refusal::new(INVALID))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Ok(Some(Refusal::new(MISSING)));
                }
                _ => return Err(Defer),
            }
            let info = match full.symlink_metadata() {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    return Ok(Some(Refusal::new(MISSING)));
                }
                Err(_) => return Err(Defer),
            };
            if !info.is_file() || info.len() > FILE_LIMIT {
                return Ok(Some(Refusal::new(INVALID)));
            }
            self.remaining = self.remaining.checked_sub(info.len()).ok_or(Defer)?;
            files.push(info)
        }
        if !worktree::tracked(self.root, &paths, self.signal) {
            return Ok(Some(Refusal::new(INVALID)));
        }
        let mut inputs = Vec::new();
        for (index, (pin, info)) in pins.iter().zip(files).enumerate() {
            if process::interrupted_exit(self.signal).is_some() {
                return Err(Defer);
            }
            let file = open(self.root, &pin.path).map_err(|_| Defer)?;
            let verified = || {
                file.metadata()
                    .is_ok_and(|m| m.is_file() && stamp(&m) == stamp(&info))
            };
            if !verified() {
                return Err(Defer);
            }
            let mut bytes = Vec::with_capacity(info.len() as usize);
            (&file)
                .take(info.len() + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| Defer)?;
            if !verified()
                || bytes.len() as u64 != info.len()
                || !self
                    .root
                    .join(&pin.path)
                    .symlink_metadata()
                    .is_ok_and(|m| stamp(&m) == stamp(&info))
            {
                return Err(Defer);
            }
            let Some(digest) = observed(pin, &bytes)? else {
                return Ok(Some(Refusal::new(MISSING)));
            };
            if digest != pin.sha256 {
                inputs.push(Mismatch {
                    index,
                    observed_sha256: digest,
                })
            }
        }
        let definition = canonical(&serde_json::to_value(service).map_err(|_| Defer)?)?;
        if !worktree::tracked(self.root, &paths, self.signal) {
            return Ok(Some(Refusal::new(INVALID)));
        }
        let definition_sha256 = (definition != expected).then_some(definition);
        Ok(
            (!inputs.is_empty() || definition_sha256.is_some()).then(|| Refusal {
                stale: Some(Stale {
                    inputs,
                    definition_sha256,
                }),
                ..Refusal::new("stale_recipe")
            }),
        )
    }
}
