//! The CLI and the compatibility reader share a bounded, per-project stamp.
//! It holds only file names and permissions. Never open a layer to warn on it.
use super::{
    BTreeSet, CString, Digest, Directory, Hex, MetadataExt, Path, Sha256, fs, io, label, local,
    output,
};
use crate::saved::Record;
use serde::{Deserialize, Serialize};
use std::{
    ffi::CStr,
    time::{Duration, Instant, SystemTime},
};
const LIMIT: usize = 16 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stamp {
    warned_at: u64,
    entries: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
}

fn acquire(dir: &Directory, name: &CStr) -> Option<fs::File> {
    let start = Instant::now();
    loop {
        match dir.file(name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL) {
            Ok(held) => return Some(held),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
        if start.elapsed() >= Duration::from_millis(500) {
            return None;
        }
        if let Ok(file) = dir.file(name, libc::O_RDONLY)
            && let Ok(meta) = file.metadata()
            && meta.len() == 0
            && meta
                .modified()
                .ok()?
                .elapsed()
                .ok()
                .is_some_and(|elapsed| elapsed > Duration::from_secs(5))
            && dir.names(name, &meta)
        {
            dir.unlink(name);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct Locked<'a> {
    held: &'a Directory,
    name: &'a CStr,
    lock: &'a CStr,
    owner: &'a fs::Metadata,
    path: &'a Path,
}

impl Locked<'_> {
    fn current(&self) -> Option<()> {
        self.held.check()?;
        self.held.names(self.lock, self.owner).then_some(())
    }
}
fn with_stamp(
    home: &Path,
    project: &Path,
    create: bool,
    visit: impl FnOnce(&Locked<'_>),
) -> Option<()> {
    let state = home.join("state");
    let dir = state.join("env-layer-mode-warnings");
    if create {
        Directory::hold(home, false)?.ensure_child(c"state").ok()?;
        Directory::hold(&state, false)?
            .ensure_child(c"env-layer-mode-warnings")
            .ok()?;
    }
    let held = Directory::hold(&dir, false)?;
    let key = format!(
        "{:x}",
        Hex(Sha256::digest(
            project.canonicalize().ok()?.to_str()?.as_bytes()
        ))
    );
    let name = CString::new(format!("{}.stamp", &key[..32])).ok()?;
    let lock = CString::new(format!("{}.stamp.lock", &key[..32])).ok()?;
    let guard = acquire(&held, &lock)?;
    let owner = guard.metadata().ok()?;
    let stamp = Locked {
        held: &held,
        name: &name,
        lock: &lock,
        owner: &owner,
        path: &dir.join(name.to_str().ok()?),
    };
    stamp.current()?;
    visit(&stamp);
    if held.names(&lock, &owner) {
        held.unlink(&lock);
    }
    Some(())
}

pub(super) fn clear(home: &Path, project: &Path) {
    let _ = with_stamp(home, project, false, |s| {
        if let Ok(file) = s.held.file(s.name, libc::O_RDONLY)
            && let Ok(m) = file.metadata()
            && s.held.names(s.name, &m)
            && s.current().is_some()
        {
            s.held.unlink(s.name);
        }
    });
}

fn collect(dir: &Path) -> Vec<(String, u32)> {
    let mut files = Vec::new();
    for item in fs::read_dir(dir).into_iter().flatten().flatten() {
        if let Ok(name) = item.file_name().into_string()
            && name != ".env.state.json"
            && local(&name)
            && let Ok(m) = item.path().symlink_metadata()
            && m.is_file()
            && m.uid() == unsafe { libc::getuid() }
            && m.mode() & 0o077 != 0
        {
            files.push((name, m.mode() & 0o777));
        }
    }
    files.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    files
}

fn emit(files: &[(String, u32)], already: &mut BTreeSet<String>) {
    for (name, mode) in files {
        if already.insert(format!("{mode:04o}\0{name}")) {
            let holds = if name.starts_with(".env") {
                "plaintext env values"
            } else {
                "machine-local env values"
            };
            output::diagnostic(&format!(
                "WARN: .hack/{} holds {holds} and is readable by other users (mode {mode:04o}). Hack makes it 0600 on its next write; to fix it now, run 'hack env fix-perms'.",
                label(name)
            ));
        }
    }
}

fn update(s: &Locked<'_>, files: &[(String, u32)]) {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX);
    let record = Record::read(s.path, LIMIT);
    let mut stamp = record
        .as_ref()
        .and_then(|r| serde_json::from_slice::<Stamp>(r.contents()).ok())
        .filter(|v| {
            now.checked_sub(v.warned_at)
                .is_some_and(|age| age < 86_400_000)
        })
        .unwrap_or_else(|| Stamp {
            warned_at: now,
            entries: BTreeSet::new(),
            truncated: false,
        });
    if stamp.truncated {
        return;
    }
    let size = stamp.entries.len();
    emit(files, &mut stamp.entries);
    if size == stamp.entries.len() {
        return;
    }
    if let Ok(mut bytes) = serde_json::to_vec(&stamp) {
        if bytes.len() >= LIMIT {
            stamp.truncated = true;
            stamp.entries.clear();
            let Ok(short) = serde_json::to_vec(&stamp) else {
                return;
            };
            bytes = short;
        }
        bytes.push(b'\n');
        let _ = s.held.publish_secret(s.name, &bytes, record.is_none(), || {
            s.current()
                .and_then(|()| match &record {
                    Some(prior) => prior.unchanged(),
                    None => Some(()),
                })
                .ok_or(io::ErrorKind::InvalidData.into())
        });
    }
}

pub(in crate::config::environment) fn warn(home: &Path, dir: &Path) {
    let files = collect(dir);
    if !files.is_empty() && with_stamp(home, dir, true, |s| update(s, &files)).is_none() {
        emit(&files, &mut BTreeSet::new());
    }
}
