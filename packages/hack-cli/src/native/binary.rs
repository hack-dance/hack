use std::{
    fs,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

/// Keep the named entry and descriptor pinned. Use the digest for byte identity.
pub(crate) struct RuntimeFile {
    file: fs::File,
    initial: fs::Metadata,
}

impl RuntimeFile {
    /// Keep a readable descriptor and verify the executable's path, mode
    /// and identity. Use executable() when a receipt binds the file's bytes.
    pub(crate) fn pin_executable(path: &Path, single_link: bool) -> Option<Self> {
        let file = Self::open(path)?;
        let m = &file.initial;
        if path.canonicalize().ok()?.as_os_str() != path.as_os_str()
            || m.mode() & 0o022 != 0
            || m.mode() & 0o111 == 0
            || m.len() == 0
            || m.len() > 256 * 1024 * 1024
            || (single_link && m.nlink() != 1)
        {
            return None;
        }
        file.check(path)?;
        Some(file)
    }

    /// Hash a pinned executable. Keep the handle across the hash and
    /// revalidate both the descriptor and the named entry before use.
    pub(crate) fn executable(path: &Path, single_link: bool) -> Option<(Self, String)> {
        let file = Self::pin_executable(path, single_link)?;
        let hash = file.digest(path)?;
        Some((file, hash))
    }

    /// Two same-length writes can share a filesystem timestamp. Re-read
    /// the held descriptor at a handoff that depends on its original bytes.
    pub(crate) fn check_digest(&self, path: &Path, expected: &str) -> Option<()> {
        (self.digest(path)? == expected).then_some(())
    }

    fn digest(&self, path: &Path) -> Option<String> {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::FileExt;
        self.check(path)?;
        let m = &self.initial;
        let mut buf = vec![0u8; 128 * 1024];
        let mut hash = Sha256::new();
        let mut offset = 0;
        while offset < m.len() {
            let n = (m.len() - offset).min(buf.len() as u64) as usize;
            self.file.read_exact_at(&mut buf[..n], offset).ok()?;
            hash.update(&buf[..n]);
            offset += n as u64;
        }
        self.check(path)?;
        Some(format!("{:x}", hack_runtime_core::Hex(hash.finalize())))
    }

    pub(crate) fn open(path: &Path) -> Option<Self> {
        if !path.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
            .ok()?;
        let initial = file.metadata().ok()?;
        let pin = Self { file, initial };
        pin.check(path)?;
        Some(pin)
    }

    pub(crate) fn read(&self, path: &Path, limit: usize) -> Option<Vec<u8>> {
        use std::os::unix::fs::FileExt;
        self.check(path)?;
        let len = usize::try_from(self.initial.len()).ok()?;
        if len > limit {
            return None;
        }
        let mut bytes = vec![0; len];
        self.file.read_exact_at(&mut bytes, 0).ok()?;
        self.check(path)?;
        Some(bytes)
    }

    pub(crate) fn check(&self, path: &Path) -> Option<()> {
        let stamp = |m: &fs::Metadata| {
            (
                m.dev(),
                m.ino(),
                m.mode(),
                m.uid(),
                m.nlink(),
                m.size(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            )
        };
        let initial = stamp(&self.initial);
        (self.initial.is_file()
            && initial == stamp(&self.file.metadata().ok()?)
            && initial == stamp(&path.symlink_metadata().ok()?))
        .then_some(())
    }
}
