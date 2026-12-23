//! Login can execute anything found on the service PATH, including a
//! non-executable file a different user could replace or chmod later.
//! Check the entire link chain in kernel order, including before '..'.
use std::{
    collections::{BTreeSet, VecDeque},
    env,
    ffi::OsString,
    fs::{self, Metadata},
    io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicUsize,
};

pub(crate) struct Tree<'a> {
    checked: BTreeSet<PathBuf>,
    signal: &'a AtomicUsize,
    admin: bool,
    uid: u32,
}

pub(crate) struct Entry {
    pub path: PathBuf,
    pub info: Metadata,
    pub complete: bool,
}

fn parts(path: &Path) -> VecDeque<OsString> {
    path.components()
        .map(|c| c.as_os_str().to_owned())
        .collect()
}

fn system_account(uid: u32, parent: &Path) -> bool {
    if !parent
        .symlink_metadata()
        .is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0)
    {
        return false;
    }
    static MIN: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let min = MIN.get_or_init(|| {
        crate::settings::read_regular(Path::new("/etc/login.defs"), 1024 * 1024)
            .ok()
            .and_then(|bytes| {
                std::str::from_utf8(&bytes).ok()?.lines().find_map(|line| {
                    let mut words = line.split_whitespace();
                    (words.next()? == "UID_MIN").then(|| words.next()?.parse().ok())?
                })
            })
            .unwrap_or(1000)
    });
    uid > 0 && uid < *min
}

impl<'a> Tree<'a> {
    pub fn new(signal: &'a AtomicUsize, admin: bool) -> Self {
        // SAFETY: getuid has no arguments and cannot fail.
        Self {
            checked: BTreeSet::new(),
            signal,
            admin,
            uid: unsafe { libc::getuid() },
        }
    }
    pub fn tight(&self, info: &Metadata) -> bool {
        info.mode() & 0o022 == 0
            || self.admin
                && cfg!(target_os = "macos")
                && info.is_dir()
                && info.uid() == 0
                && info.gid() == 80
                && info.mode() & 2 == 0
    }
    fn entry(&mut self, path: &Path, m: &Metadata, socket: bool) -> Option<()> {
        if m.uid() != 0
            && m.uid() != self.uid
            && !(m.is_file() && system_account(m.uid(), path.parent()?))
        {
            return None;
        }
        if !(m.is_symlink()
            || self.tight(m)
            || m.is_dir() && m.mode() & 0o1000 != 0 && !socket
            || socket && m.file_type().is_socket())
        {
            return None;
        }
        self.checked.insert(path.to_owned());
        (self.checked.len() <= 16384).then_some(())
    }
    pub fn path(&mut self, path: &Path) -> Option<Entry> {
        self.walk(path, false)
    }
    pub fn socket(&mut self, path: &Path) -> Option<()> {
        let e = self.walk(path, true)?;
        (!e.complete || e.info.file_type().is_socket()).then_some(())
    }
    fn walk(&mut self, path: &Path, socket: bool) -> Option<Entry> {
        if !path.is_absolute() {
            return None;
        }
        let mut queue = parts(path);
        let mut pos = PathBuf::from("/");
        let mut hops = 0;
        while let Some(seg) = queue.pop_front() {
            if crate::process::interrupted_exit(self.signal).is_some() {
                return None;
            }
            match Path::new(&seg).components().next()? {
                Component::RootDir => pos = PathBuf::from("/"),
                Component::ParentDir => {
                    pos.pop();
                }
                Component::CurDir => {}
                Component::Normal(name) => {
                    let next = pos.join(name);
                    let m = match next.symlink_metadata() {
                        Ok(m) => m,
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            let info = pos.symlink_metadata().ok()?;
                            return (info.is_dir() && self.tight(&info)).then_some(Entry {
                                path: pos,
                                info,
                                complete: false,
                            });
                        }
                        _ => return None,
                    };
                    self.entry(&next, &m, socket)?;
                    if m.is_symlink() {
                        hops += 1;
                        if hops > 64 {
                            return None;
                        }
                        let mut link = parts(&fs::read_link(next).ok()?);
                        link.append(&mut queue);
                        queue = link;
                    } else {
                        if !queue.is_empty() && !m.is_dir() {
                            return None;
                        }
                        pos = next;
                    }
                }
                _ => return None,
            }
        }
        let info = pos.symlink_metadata().ok()?;
        self.entry(&pos, &info, socket)?;
        if info.is_symlink() {
            return None;
        }
        Some(Entry {
            path: pos,
            info,
            complete: true,
        })
    }
    pub fn executable(&mut self, exe: &Path) -> Option<()> {
        let e = self.path(exe)?;
        (e.complete && e.info.is_file() && e.info.mode() & 0o111 != 0).then_some(())
    }
    pub fn programs(&mut self, path: &str) -> Option<()> {
        let mut scanned = BTreeSet::new();
        for dir in env::split_paths(path) {
            let e = self.path(&dir)?;
            if !self.tight(&e.info) || !e.info.is_dir() {
                return None;
            }
            if e.complete && scanned.insert(e.path.clone()) {
                for item in fs::read_dir(&e.path).ok()? {
                    let item = item.ok()?;
                    if item.file_type().ok()?.is_dir() {
                        continue;
                    }
                    self.path(&item.path())?;
                }
            }
        }
        Some(())
    }
    #[cfg(target_os = "macos")]
    pub fn finish(self) -> Option<()> {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(15);
        let entries: Vec<_> = self.checked.iter().collect();
        if entries.is_empty() {
            return None;
        }
        for chunk in entries.chunks(128) {
            let mut list = std::process::Command::new("/bin/ls");
            list.env_clear()
                .env("LC_ALL", "C")
                .args(["-blde", "--"])
                .args(chunk);
            let time = deadline
                .checked_duration_since(Instant::now())?
                .min(Duration::from_secs(3));
            let out = crate::process::Task::inspect(&mut list, self.signal, time)?;
            let text = std::str::from_utf8(&out).ok()?;
            if text.trim().is_empty() || !crate::inputs::read_only_acl(text) {
                return None;
            }
        }
        Some(())
    }
    #[cfg(not(target_os = "macos"))]
    pub fn finish(self) -> Option<()> {
        crate::process::interrupted_exit(self.signal)
            .is_none()
            .then_some(())
    }
}
