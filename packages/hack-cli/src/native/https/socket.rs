//! Private control and Ed25519 challenge sockets. Publish by linking the
//! already-listening socket. Rust never unlinks the path on listener drop.
use super::{storage::socket, wire};
use crate::saved::Directory;
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::signature::{self, Ed25519KeyPair, KeyPair};
use std::{
    ffi::CString,
    fs,
    io::{self, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(super) struct Published {
    pub listener: UnixListener,
    pub path: PathBuf,
    pub id: (u64, u64),
    parent: Directory,
    removed: bool,
}
impl Published {
    pub fn bind(dir: &Directory, name: &str) -> Option<Self> {
        dir.check()?;
        if !matches!(name, "control.sock" | "owner.sock") {
            return None;
        }
        let parent = Directory::hold(dir.path(), true)?;
        let path = dir.path().join(name);
        let temporary = format!(".{}", &super::random_id()?[..name.len() - 1]);
        let stage = dir.path().join(&temporary);
        let staging = CString::new(temporary).ok()?;
        let listener = UnixListener::bind(&stage).ok()?;
        let m = stage.symlink_metadata().ok()?;
        if !m.file_type().is_socket()
            || m.uid() != unsafe { libc::getuid() }
            || !dir.names(&staging, &m)
        {
            return None;
        }
        let id = (m.dev(), m.ino());
        let published = (|| {
            // Set the staged entry's mode without changing process-wide
            // umask or following a replacement symlink.
            if unsafe {
                libc::fchmodat(
                    dir.as_raw_fd(),
                    staging.as_ptr(),
                    0o600,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                return None;
            }
            parent.check()?;
            if socket(&stage)? != id {
                return None;
            }
            listener.set_nonblocking(true).ok()?;
            fs::hard_link(&stage, &path).ok()?;
            (socket(&path)? == id).then_some(())
        })();
        if dir.names(&staging, &m) {
            dir.unlink(&staging);
        }
        published?;
        let held = Self {
            listener,
            path,
            id,
            parent,
            removed: false,
        };
        held.check()?;
        Some(held)
    }
    pub fn check(&self) -> Option<()> {
        self.parent.check()?;
        (!self.removed && socket(&self.path)? == self.id).then_some(())
    }
    pub fn retire(&mut self) -> Option<()> {
        if self.removed {
            return Some(());
        }
        self.check()?;
        let name = CString::new(self.path.file_name()?.to_str()?).ok()?;
        self.parent.unlink(&name);
        self.removed = true;
        crate::inputs::absent(&self.path).then_some(())
    }
}
impl Drop for Published {
    fn drop(&mut self) {
        let _ = self.retire();
    }
}

// RFC 8410 SubjectPublicKeyInfo prefix for a 32-byte Ed25519 public key.
const SPKI: &[u8] = &[
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

pub(super) struct Challenge {
    pub published: Published,
    pub public_key: String,
    stop: Option<UnixStream>,
    worker: Option<thread::JoinHandle<Option<()>>>,
}
impl Challenge {
    pub fn start(storage: &Directory) -> Option<Self> {
        let mut seed = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *seed).ok()?;
        let key = Ed25519KeyPair::from_seed_unchecked(&*seed).ok()?;
        let public_key = STANDARD.encode([SPKI, key.public_key().as_ref()].concat());
        let published = Published::bind(storage, "owner.sock")?;
        let listener = published.listener.try_clone().ok()?;
        let (stop, other) = UnixStream::pair().ok()?;
        let worker = thread::Builder::new()
            .name("https-owner-proof".into())
            .spawn(move || serve(listener, other, key))
            .ok()?;
        Some(Self {
            published,
            public_key,
            worker: Some(worker),
            stop: Some(stop),
        })
    }
    pub fn check(&self) -> Option<()> {
        self.published.check()?;
        (!self.worker.as_ref()?.is_finished()).then_some(())
    }
    pub fn close(&mut self) -> Option<()> {
        drop(self.stop.take());
        if let Some(worker) = self.worker.take() {
            worker.join().ok()??;
        }
        self.published.retire()
    }
}
impl Drop for Challenge {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn serve(listener: UnixListener, stop: UnixStream, key: Ed25519KeyPair) -> Option<()> {
    let mut fds = [stop.as_raw_fd(), listener.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    loop {
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        if fds[0].revents != 0 {
            return Some(());
        }
        if fds[1].revents & libc::POLLIN == 0 {
            return None;
        }
        match listener.accept() {
            Ok((mut client, _)) => {
                // Darwin inherits O_NONBLOCK from the listener. A peer can
                // connect before its nonce is ready, so enable timed writes too.
                if client.set_nonblocking(false).is_err() {
                    continue;
                }
                let deadline = Instant::now() + Duration::from_secs(1);
                if let Some(nonce) = exact::<32>(&mut client, deadline, false)
                    && client
                        .set_write_timeout(Some(Duration::from_millis(100)))
                        .is_ok()
                {
                    let _ = client.write_all(key.sign(&nonce).as_ref());
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return None,
        }
    }
}

fn exact<const N: usize>(socket: &mut UnixStream, deadline: Instant, eof: bool) -> Option<[u8; N]> {
    let mut data = [0u8; 65];
    let mut n = 0;
    loop {
        let read = wire::read(socket, &mut data[n..=N], deadline, || true).ok()?;
        if read == 0 {
            return (n == N).then(|| data[..N].try_into().ok())?;
        }
        n += read;
        if n > N {
            return None;
        }
        if n == N && !eof {
            return data[..N].try_into().ok();
        }
    }
}
pub(super) fn verify(path: &Path, public: &str, until: Instant) -> Option<()> {
    let deadline = until.min(Instant::now() + Duration::from_secs(1));
    let der = STANDARD.decode(public).ok()?;
    let key = der.strip_prefix(SPKI)?;
    if key.len() != 32 {
        return None;
    }
    let mut nonce = [0; 32];
    getrandom::fill(&mut nonce).ok()?;
    let mut stream = wire::connect(path, deadline)?;
    stream
        .set_write_timeout(Some(deadline.checked_duration_since(Instant::now())?))
        .ok()?;
    stream.write_all(&nonce).ok()?;
    let answer = exact::<64>(&mut stream, deadline, true)?;
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(&nonce, &answer)
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::DirBuilderExt;
    #[test]
    fn the_challenge_is_live_and_retirement_preserves_a_replaced_socket() {
        let path = Path::new(if cfg!(target_os = "macos") {
            "/private/tmp"
        } else {
            "/tmp"
        })
        .join(super::super::random_id().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let dir = Directory::hold(&path, true).unwrap();
        let mut owner = Challenge::start(&dir).unwrap();
        let socket = path.join("owner.sock");
        assert!(Challenge::start(&dir).is_none());
        let until = Instant::now() + Duration::from_secs(4);
        let mut paused = wire::connect(&socket, until).unwrap();
        thread::sleep(Duration::from_millis(35));
        paused.write_all(&[42; 32]).unwrap();
        exact::<64>(&mut paused, until, true).unwrap();
        verify(&socket, &owner.public_key, until).unwrap();
        let wrong = STANDARD.encode([SPKI, &[0; 32]].concat());
        assert!(verify(&socket, &wrong, until).is_none());
        fs::rename(&socket, path.join("saved")).unwrap();
        let mut next = Challenge::start(&dir).unwrap();
        assert!(owner.close().is_none());
        assert!(verify(&socket, &owner.public_key, until).is_none());
        verify(&socket, &next.public_key, until).unwrap();
        next.close().unwrap();
        drop(owner);
        fs::remove_file(path.join("saved")).unwrap();
        fs::remove_dir(path).unwrap();
    }
}
