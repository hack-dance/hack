use crate::daemon::{paths::Paths, status};
use crate::{inputs::identity, saved::Directory, settings};
use hack_runtime_core::provider::DaemonProcess;
use socket2::{Domain, SockAddr, Socket, Type};
use std::{
    ffi::CString,
    fs::Metadata,
    io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) const CHANGED: &str = "hackd state changed or its ownership could not be confirmed; left existing state in place | Check: hack daemon status";
pub(super) type Checked<T> = Result<T, &'static str>;

struct Entry {
    path: PathBuf,
    dir: Option<Directory>,
    observed: Option<Metadata>,
}

fn metadata(path: &Path) -> Checked<Option<Metadata>> {
    match path.symlink_metadata() {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(CHANGED),
    }
}

impl Entry {
    fn read(path: PathBuf, socket: bool) -> Checked<Self> {
        let parent = path.parent().ok_or(CHANGED)?;
        let dir = metadata(parent)?
            .map(|_| {
                Directory::hold(&parent.canonicalize().map_err(|_| CHANGED)?, false).ok_or(CHANGED)
            })
            .transpose()?;
        let observed = metadata(&path)?;
        if let Some(m) = &observed
            && (m.uid() != unsafe { libc::getuid() }
                || m.nlink() != 1
                || if socket {
                    !(m.file_type().is_socket() || (m.is_file() && m.len() == 0))
                } else {
                    !m.is_file() || m.len() > 4096 || m.mode() & 0o022 != 0
                })
        {
            return Err(CHANGED);
        }
        let entry = Self {
            path,
            dir,
            observed,
        };
        entry.check(false)?;
        Ok(entry)
    }

    fn name(&self) -> Checked<CString> {
        CString::new(self.path.file_name().ok_or(CHANGED)?.as_encoded_bytes()).map_err(|_| CHANGED)
    }

    fn check(&self, allow_gone: bool) -> Checked<bool> {
        let parent = self.path.parent().ok_or(CHANGED)?;
        // A short socket directory is itself removed on a clean daemon exit.
        if allow_gone && metadata(parent)?.is_none() {
            return Ok(false);
        }
        if let Some(dir) = &self.dir {
            dir.check().ok_or(CHANGED)?;
            if !dir.same_location(&parent.symlink_metadata().map_err(|_| CHANGED)?) {
                return Err(CHANGED);
            }
        } else if metadata(parent)?.is_some() {
            return Err(CHANGED);
        }
        match (self.observed.as_ref(), metadata(&self.path)?) {
            (Some(m), Some(now))
                if identity(m) == identity(&now)
                    && self.dir.as_ref().ok_or(CHANGED)?.names(&self.name()?, m) =>
            {
                Ok(true)
            }
            (None, None) => Ok(false),
            (_, None) if allow_gone => Ok(false),
            _ => Err(CHANGED),
        }
    }

    fn accepting(&self) -> Checked<bool> {
        if !self.check(true)?
            || !self
                .observed
                .as_ref()
                .is_some_and(|m| m.file_type().is_socket())
        {
            return Ok(false);
        }
        let socket = Socket::new(Domain::UNIX, Type::STREAM, None).map_err(|_| CHANGED)?;
        let addr = SockAddr::unix(&self.path).map_err(|_| CHANGED)?;
        match socket.connect_timeout(&addr, Duration::from_millis(250)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => Ok(false),
            _ => Err(CHANGED),
        }
    }

    fn remove(&self) -> Checked<bool> {
        if !self.check(true)? {
            return Ok(false);
        }
        let dir = self.dir.as_ref().ok_or(CHANGED)?;
        let name = self.name()?;
        if !dir.names(&name, self.observed.as_ref().ok_or(CHANGED)?) {
            return Err(CHANGED);
        }
        dir.unlink(&name);
        if metadata(&self.path)?.is_some() {
            return Err(CHANGED);
        }
        Ok(true)
    }
}

pub(super) struct State {
    pub pid: Option<i64>,
    pub sockets: Vec<PathBuf>,
    pidfile: Entry,
    record: Entry,
    endpoints: Vec<Entry>,
}
impl State {
    pub fn read(paths: &Paths) -> Checked<Self> {
        if paths.refusal.is_some() {
            return Err(CHANGED);
        }
        let pidfile = Entry::read(paths.root.join("hackd.pid"), false)?;
        let pid = status::read_pid(&paths.root);
        if pidfile.observed.is_some() {
            let raw = settings::read_regular(&pidfile.path, 4096).map_err(|_| CHANGED)?;
            let word = settings::trim(std::str::from_utf8(&raw).map_err(|_| CHANGED)?);
            if !word.is_empty() && (pid.is_none() || word.parse().ok() != pid) {
                return Err(CHANGED);
            }
        }
        let record = Entry::read(paths.root.join("hackd.socket-path"), false)?;
        if record.observed.is_some() {
            let bytes = settings::read_regular(&record.path, 4096).map_err(|_| CHANGED)?;
            if Path::new(settings::trim(
                std::str::from_utf8(&bytes).map_err(|_| CHANGED)?,
            )) != paths.socket
            {
                return Err(CHANGED);
            }
        }
        let sockets = paths.sockets().ok_or(CHANGED)?;
        let endpoints = sockets
            .iter()
            .map(|p| Entry::read(p.clone(), true))
            .collect::<Checked<_>>()?;
        let state = Self {
            pid,
            sockets,
            pidfile,
            record,
            endpoints,
        };
        state.check(false)?;
        Ok(state)
    }
    pub fn check(&self, allow_gone: bool) -> Checked<()> {
        self.pidfile.check(allow_gone)?;
        self.record.check(allow_gone)?;
        for endpoint in &self.endpoints {
            endpoint.check(allow_gone)?;
        }
        Ok(())
    }
    /// A detached child must claim a vacant namespace. It has no
    /// authority to clear state or stop a late claimant.
    pub fn require_vacant(&self) -> Checked<()> {
        if self.pidfile.observed.is_some()
            || self.record.observed.is_some()
            || self.endpoints.iter().any(|entry| entry.observed.is_some())
            || !self.listeners()?.is_empty()
        {
            return Err(CHANGED);
        }
        self.check(false)
    }
    pub fn listeners(&self) -> Checked<std::collections::BTreeSet<i32>> {
        DaemonProcess::listeners(&self.sockets).map_err(|_| CHANGED)
    }
    pub fn api_accepting(&self) -> Checked<bool> {
        self.endpoints.first().ok_or(CHANGED)?.accepting()
    }

    /// Doctor owns the API socket, path record and stale PID only. The
    /// full daemon clear also owns the private runtime endpoints.
    pub fn cleanup_api(&self) -> Checked<bool> {
        self.cleanup_endpoints(false, self.endpoints.get(..1).ok_or(CHANGED)?)
    }
    pub fn cleanup(&self, unrelated: bool) -> Checked<bool> {
        self.cleanup_endpoints(unrelated, &self.endpoints)
    }
    fn cleanup_endpoints(&self, unrelated: bool, entries: &[Entry]) -> Checked<bool> {
        if (!unrelated && self.pid.is_some_and(status::running)) || !self.listeners()?.is_empty() {
            return Err(CHANGED);
        }
        self.check(true)?;
        for endpoint in &self.endpoints {
            if endpoint.accepting()? {
                return Err(CHANGED);
            }
        }
        // Keep the PID until the socket names have been retired. Each unlink
        // requires both the original parent descriptor and the sampled inode.
        let mut changed = false;
        for endpoint in entries {
            self.check(true)?;
            changed |= endpoint.remove()?;
        }
        self.check(true)?;
        self.record.remove()?;
        self.check(true)?;
        Ok(self.pidfile.remove()? || changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, fs, os::unix::fs::DirBuilderExt};
    #[test]
    fn replacement_of_a_pid_or_socket_after_observation_cancels_cleanup() {
        let home = env::temp_dir().join(format!("daemon-change-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let paths = Paths::resolve(&home).unwrap();
        fs::create_dir(&paths.root).unwrap();
        let file = paths.root.join("hackd.pid");
        let socket = paths.root.join("hackd.sock");
        let before = State::read(&paths).unwrap();
        before.require_vacant().unwrap();
        fs::write(&file, "9007199254740991").unwrap();
        assert!(before.require_vacant().is_err());
        assert!(State::read(&paths).unwrap().require_vacant().is_err());
        fs::write(&socket, b"").unwrap();
        for name in [&file, &socket] {
            let entry = Entry::read(name.clone(), name == &socket).unwrap();
            let replacement = paths.root.join("new");
            fs::write(&replacement, fs::read(name).unwrap()).unwrap();
            fs::rename(replacement, name).unwrap();
            assert!(entry.remove().is_err());
            assert!(file.exists() && socket.exists());
        }
        fs::remove_dir_all(home).unwrap();
    }
}
