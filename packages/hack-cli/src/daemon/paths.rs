//! Resolve the same per-home socket as hackd. A long home can require
//! shortening only the internal sockets. In that case the API stays put.
//! Observation never creates directories or repairs their permissions.
use crate::settings;
use hack_runtime_core::Hex;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs, io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
};

const API: &str = "hackd.sock";
const LONGEST: &str = "gateway.internal.sock";
const LIMIT: usize = if cfg!(target_os = "macos") { 103 } else { 107 };

pub(super) struct Paths {
    pub root: PathBuf,
    pub socket: PathBuf,
    pub refusal: Option<String>,
}

fn uid() -> u32 {
    unsafe { libc::getuid() }
}

fn fits(dir: &Path, name: &str) -> bool {
    dir.join(name).as_os_str().len() <= LIMIT
}

fn canonical_prefix(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors() {
        if let Ok(prefix) = ancestor.canonicalize() {
            return Some(if path == ancestor {
                prefix
            } else {
                prefix.join(path.strip_prefix(ancestor).ok()?)
            });
        }
    }
    None
}

// Check both the named ancestors and the targets of symlinks, including
// components skipped by '..' in the link target. Sticky shared directories
// are valid. Hack may tighten its own directories on a later daemon start.
fn inspect(dir: &Path, repairable: Option<&Path>, stop_at_link: bool) -> Result<(), String> {
    if !dir.is_absolute() {
        return Err(format!("{} is not an absolute path", dir.display()));
    }
    let mut queue: VecDeque<_> = dir.iter().map(ToOwned::to_owned).collect();
    let mut path = PathBuf::from("/");
    let mut links = 0;
    while let Some(part) = queue.pop_front() {
        if part == "." {
            continue;
        }
        if part == ".." {
            path.pop();
            continue;
        }
        path.push(part);
        let meta = match path.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("{} could not be inspected: {e}", path.display())),
        };
        if meta.uid() != 0 && meta.uid() != uid() {
            return Err(format!(
                "{} is owned by another user (uid {})",
                path.display(),
                meta.uid()
            ));
        }
        if meta.is_symlink() {
            if stop_at_link && queue.is_empty() {
                return Ok(());
            }
            links += 1;
            let link = fs::read_link(&path)
                .map_err(|_| format!("{} could not be inspected", path.display()))?;
            if links > 64 {
                return Err(format!(
                    "{} has too many symlink hops to check",
                    dir.display()
                ));
            }
            path.pop();
            for part in link.iter().rev() {
                queue.push_front(part.to_owned());
            }
            continue;
        }
        let owned = meta.uid() == uid() && repairable.is_some_and(|home| path.starts_with(home));
        if meta.mode() & 0o022 != 0 && !(meta.is_dir() && (meta.mode() & 0o1000 != 0 || owned)) {
            return Err(format!(
                "{0} is writable by other users (mode {1:o}); run: chmod go-w {0}",
                path.display(),
                meta.mode() & 0o777
            ));
        }
    }
    Ok(())
}

/// Another account must not be able to replace a program or its links.
pub(super) fn trusted(path: &Path) -> Result<(), String> {
    inspect(path, None, false)
}

fn refusal(root: &Path) -> Option<String> {
    let home = canonical_prefix(root.parent()?);
    if let Err(reason) = inspect(root, home.as_deref(), true) {
        return Some(format!(
            "hackd state directory {} is not safe from other users: {reason}",
            root.display()
        ));
    }
    let meta = root.symlink_metadata().ok()?;
    if !meta.is_dir() {
        return Some(format!(
            "hackd state directory {} is not a plain directory; review it, remove or rename it, and start hackd again",
            root.display()
        ));
    }
    (meta.uid()!=uid()).then(||format!("hackd state directory {} is owned by another user (uid {}); remove or rename it and start hackd again",root.display(),meta.uid()))
}

fn owned_dir(path: &Path, private: bool) -> bool {
    match path.symlink_metadata() {
        Ok(m) => m.is_dir() && m.uid() == uid() && (!private || m.mode() & 0o077 == 0),
        Err(e) => !private && e.kind() == io::ErrorKind::NotFound,
    }
}

fn recorded(root: &Path, relative: &Path) -> Option<PathBuf> {
    let path = root.join("hackd.socket-path");
    let m = path.symlink_metadata().ok()?;
    if m.uid() != uid() || m.nlink() != 1 || m.mode() & 0o022 != 0 {
        return None;
    }
    let bytes = settings::read_regular(&path, 4096).ok()?;
    let text = settings::trim(std::str::from_utf8(&bytes).ok()?);
    let socket = Path::new(text);
    let dir = socket.parent()?;
    if socket.file_name()? != API
        || !socket.is_absolute()
        || settings::absolute(socket)? != socket
        || !dir.ends_with(relative)
        || !fits(dir, LONGEST)
        || !owned_dir(dir, true)
        || !owned_dir(dir.parent()?, true)
    {
        return None;
    }
    inspect(dir, None, true).ok()?;
    Some(dir.into())
}

fn short_dir(root: &Path, prefer_record: bool) -> Option<PathBuf> {
    let digest = Sha256::digest(canonical_prefix(root)?.to_str()?.as_bytes());
    let relative = PathBuf::from(format!("hack-{}/{:x}", uid(), Hex(&digest[..12])));
    if prefer_record && let Some(dir) = recorded(root, &relative) {
        return Some(dir);
    }
    let xdg = settings::var("XDG_RUNTIME_DIR")?;
    [Path::new(&xdg), Path::new("/tmp")]
        .into_iter()
        .find_map(|base| {
            inspect(base, None, false).ok()?;
            let base = base.canonicalize().ok()?;
            let dir = base.join(&relative);
            (base.is_dir()
                && fits(&dir, LONGEST)
                && owned_dir(dir.parent()?, false)
                && owned_dir(&dir, false))
            .then_some(dir)
        })
}

impl Paths {
    pub(super) fn sockets(&self) -> Option<Vec<PathBuf>> {
        let dir = if fits(&self.root, LONGEST) {
            self.root.clone()
        } else {
            short_dir(&self.root, !fits(&self.root, API))?
        };
        Some(vec![
            self.socket.clone(),
            dir.join("hackd.internal.sock"),
            dir.join(LONGEST),
        ])
    }

    pub fn resolve(home: &Path) -> Option<Self> {
        let root = home.join("daemon");
        let direct = fits(&root, API);
        let mut socket = root.join(API);
        let mut refusal = refusal(&root);
        if !fits(&root, LONGEST) {
            let short = short_dir(&root, !direct)?;
            if !direct {
                socket = short.join(API);
            }
            if refusal.is_none()
                && let Err(reason) = inspect(&short, None, true)
            {
                refusal = Some(format!(
                    "hackd runtime socket directory {} is not safe from other users: {reason}",
                    short.display()
                ));
            }
        }
        Some(Self {
            root,
            socket,
            refusal,
        })
    }

    pub fn can_probe(&self) -> bool {
        self.refusal.is_none()
            && self
                .socket
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_socket() && m.uid() == uid())
    }
}
