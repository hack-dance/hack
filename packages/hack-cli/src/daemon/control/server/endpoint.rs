use super::{CHANGED, Checked, Paths};
use crate::{inputs::identity, output, saved::Directory};
use std::{
    ffi::{CStr, CString},
    fs::{self, File, Metadata},
    io::Write,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
};

struct Owned {
    dir: Directory,
    path: PathBuf,
    name: CString,
    original: Metadata,
}
impl Owned {
    fn check(&self) -> Checked<()> {
        if self.dir.check().is_none()
            || !self.dir.names(&self.name, &self.original)
            || !self
                .path
                .symlink_metadata()
                .is_ok_and(|m| identity(&m) == identity(&self.original))
        {
            return Err(CHANGED);
        }
        Ok(())
    }
    fn write(root: &Path, name: &CStr, bytes: &[u8]) -> Checked<Self> {
        let dir = Directory::hold(root, false).ok_or(CHANGED)?;
        let mut file = dir
            .file(name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)
            .map_err(|_| CHANGED)?;
        let metadata = file.metadata().map_err(|_| CHANGED)?;
        if file.write_all(bytes).is_err() {
            if dir.names(name, &metadata) {
                dir.unlink(name)
            }
            return Err(CHANGED);
        }
        let original = file.metadata().map_err(|_| CHANGED)?;
        let path = root.join(name.to_str().map_err(|_| CHANGED)?);
        let held = Self {
            dir,
            path,
            name: name.into(),
            original,
        };
        held.check()?;
        Ok(held)
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        if self.check().is_ok() {
            self.dir.unlink(&self.name)
        }
    }
}

pub(super) struct Endpoint {
    pub listener: UnixListener,
    socket: Owned,
    record: Option<Owned>,
    pid: Owned,
    log: File,
}

fn ensure(path: &Path, private: bool) -> Checked<Directory> {
    if !path.is_absolute() {
        return Err(CHANGED);
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)
        .map_err(|_| CHANGED)?;
    let real = path.canonicalize().map_err(|_| CHANGED)?;
    let dir = Directory::hold(&real, private).ok_or(CHANGED)?;
    if !dir.same_location(&path.symlink_metadata().map_err(|_| CHANGED)?) {
        return Err(CHANGED);
    }
    Ok(dir)
}

impl Endpoint {
    pub fn bind(paths: &Paths) -> Checked<Self> {
        if paths.refusal.is_some() {
            return Err(CHANGED);
        }
        // The foreground process has no other work. Set its creation mask
        // before creating threads or exposing a Unix socket.
        unsafe {
            libc::umask(0o077);
        }
        let home = paths.root.parent().ok_or(CHANGED)?;
        ensure(home, false)?
            .ensure_child(c"daemon")
            .map_err(|_| CHANGED)?;
        let root = paths.root.canonicalize().map_err(|_| CHANGED)?;
        let dir = Directory::hold(&root, false).ok_or(CHANGED)?;
        if !dir.same_location(&paths.root.symlink_metadata().map_err(|_| CHANGED)?) {
            return Err(CHANGED);
        }
        let parent = paths.socket.parent().ok_or(CHANGED)?;
        let redirected = parent != paths.root;
        if redirected {
            ensure(parent.parent().ok_or(CHANGED)?, true)?;
        }
        let owner = ensure(parent, redirected)?;
        let selected = Paths::resolve(home).ok_or(CHANGED)?;
        if selected.refusal.is_some() || selected.socket != paths.socket {
            return Err(CHANGED);
        }
        let log = dir
            .file(
                c"hackd.log",
                libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND,
            )
            .map_err(|_| CHANGED)?;
        let pid = Owned::write(
            &root,
            c"hackd.pid",
            format!("{}\n", std::process::id()).as_bytes(),
        )?;
        let record = if redirected {
            Some(Owned::write(
                &root,
                c"hackd.socket-path",
                paths.socket.as_os_str().as_encoded_bytes(),
            )?)
        } else {
            None
        };
        let listener = UnixListener::bind(&paths.socket).map_err(|_| CHANGED)?;
        let original = paths.socket.symlink_metadata().map_err(|_| CHANGED)?;
        if !original.file_type().is_socket()
            || original.nlink() != 1
            || original.uid() != unsafe { libc::getuid() }
            || original.mode() & 0o077 != 0
        {
            return Err(CHANGED);
        }
        let socket = Owned {
            dir: owner,
            path: paths.socket.clone(),
            name: c"hackd.sock".into(),
            original,
        };
        listener.set_nonblocking(true).map_err(|_| CHANGED)?;
        let endpoint = Self {
            listener,
            socket,
            record,
            pid,
            log,
        };
        endpoint.check()?;
        Ok(endpoint)
    }
    pub fn check(&self) -> Checked<()> {
        self.pid.check()?;
        if let Some(record) = &self.record {
            record.check()?
        }
        self.socket.check()
    }
    pub fn event(&mut self, event: &str) {
        let _ = writeln!(self.log, "{} [hackd] {event}", output::now());
    }
}
