//! A single-use local endpoint. Never rely on access to the socket path
//! alone. Authenticate the same UID and the PID that tmux reports.
use super::*;
use std::{
    env,
    fs::{self, DirBuilder},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
};

pub(super) struct Endpoint {
    root: PathBuf,
    dir: Directory,
    pub path: PathBuf,
    listener: UnixListener,
    socket: fs::Metadata,
}

impl Endpoint {
    pub fn bind() -> Option<Self> {
        let suffix = format!("h5-{}", process::uuid().ok()?);
        let mut root = env::temp_dir().canonicalize().ok()?.join(&suffix);
        if root.as_os_str().len() > 96 {
            root = PathBuf::from("/tmp").canonicalize().ok()?.join(&suffix);
        }
        DirBuilder::new().mode(0o700).create(&root).ok()?;
        let path = root.join("job");
        let result = (|| {
            let dir = Directory::hold(&root, true)?;
            let listener = UnixListener::bind(&path).ok()?;
            let socket = fs::symlink_metadata(&path).ok()?;
            let result = Self {
                root: root.clone(),
                dir,
                path,
                listener,
                socket,
            };
            result.listener.set_nonblocking(true).ok()?;
            Some(result)
        })();
        if result.is_none() {
            let _ = fs::remove_dir(root);
        }
        result
    }

    pub fn accept(&self, pid: u32, signal: &AtomicUsize) -> Option<UnixStream> {
        let until = Instant::now() + Duration::from_secs(6);
        loop {
            if Instant::now() >= until || interrupted_exit(signal).is_some() {
                return None;
            }
            match self.listener.accept() {
                Ok((peer, _)) => {
                    self.dir.check()?;
                    let meta = self.path.symlink_metadata().ok()?;
                    if meta.dev() != self.socket.dev()
                        || meta.ino() != self.socket.ino()
                        || identity(&peer) != Some(pid)
                    {
                        return None;
                    }
                    peer.set_nonblocking(false).ok()?;
                    return Some(peer);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(_) => return None,
            }
        }
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if self.dir.check().is_some()
            && let Ok(meta) = self.path.symlink_metadata()
            && meta.dev() == self.socket.dev()
            && meta.ino() == self.socket.ino()
        {
            let _ = fs::remove_file(&self.path);
            let _ = fs::remove_dir(&self.root);
        }
    }
}

use crate::process::unix::peer_pid as identity;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_unrelated_client_cannot_receive_the_job() {
        let ep = Endpoint::bind().unwrap();
        let _socket = UnixStream::connect(&ep.path).unwrap();
        assert!(
            ep.accept(std::process::id() + 1, &AtomicUsize::new(0))
                .is_none()
        );
        let dir = ep.root.clone();
        drop(ep);
        assert!(!dir.exists());
    }
}
