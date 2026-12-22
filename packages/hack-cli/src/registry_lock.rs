//! Interoperate with projects-registry-lock.ts. The activity log can wait
//! for a dead-owner recovery. A Compose writer transfers an occupied lock
//! before any effects, and cannot recover or replay a late conflict.
pub(crate) mod wait;
use crate::{process::uuid, saved::Directory};
use std::{
    ffi::{CStr, CString},
    fs::{File, Metadata},
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
};

/// Both the current two-line receipt and the historical PID-only receipt
/// must be understood. Never use zero or a negative PID for a liveness check.
pub(crate) fn pid(text: &str) -> Option<i32> {
    let text = text.strip_suffix('\n')?;
    let digits = match text.split_once('\n') {
        Some((p, nonce))
            if nonce.len() == 36
                && nonce
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-') =>
        {
            p
        }
        None => text,
        _ => return None,
    };
    if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

pub fn same(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

pub fn receipt() -> io::Result<String> {
    Ok(format!("{}\n{}\n", std::process::id(), uuid()?))
}

pub fn no_links(error: &io::Error) -> bool {
    error
        .raw_os_error()
        .is_some_and(|code| [libc::EPERM, libc::ENOTSUP, libc::EOPNOTSUPP].contains(&code))
}

/// Hold the published inode until release. Neither a new receipt with the
/// same PID nor a replacement inode with the same bytes is ours to remove.
pub struct Claim<'a> {
    dir: &'a Directory,
    name: &'a CStr,
    file: File,
    bytes: String,
}

impl Claim<'_> {
    pub fn owns(&self) -> Option<()> {
        let current = self.dir.file(self.name, libc::O_RDONLY).ok()?;
        let pinned = self.file.metadata().ok()?;
        let mut bytes = Vec::new();
        current.take(129).read_to_end(&mut bytes).ok()?;
        (bytes == self.bytes.as_bytes() && self.dir.names(self.name, &pinned)).then_some(())
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if self.owns().is_some() {
            self.dir.unlink(self.name);
        }
    }
}

pub fn try_claim<'a>(dir: &'a Directory, name: &'a CStr) -> io::Result<Claim<'a>> {
    let stage = CString::new(format!("{}.{}.owner", name.to_string_lossy(), uuid()?))?;
    let bytes = receipt()?;
    let mut file = dir.file(&stage, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
    let result = (|| {
        file.write_all(bytes.as_bytes())?;
        dir.publish_exclusive(&stage, name, &file)
    })();
    if file.metadata().is_ok_and(|m| dir.names(&stage, &m)) {
        dir.unlink(&stage);
    }
    result?;
    let claim = Claim {
        dir,
        name,
        file,
        bytes,
    };
    claim.owns().ok_or(io::ErrorKind::InvalidData)?;
    Ok(claim)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::DirBuilderExt, path::Path};

    fn with_dir(check: impl FnOnce(&Directory, &Path)) {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(uuid().unwrap());
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let dir = Directory::hold(&root, true).unwrap();
        check(&dir, &root.join("claim"));
        // This also catches a leaked staging file on a failed claim.
        fs::remove_dir(&root).unwrap();
    }

    #[test]
    fn equal_registry_bytes_on_a_replacement_inode_are_not_the_locked_selection() {
        with_dir(|dir, target| {
            let root = target.parent().unwrap();
            let file = root.join("projects.json");
            let original = br#"{"version":1,"projects":[]}"#;
            fs::write(&file, original).unwrap();
            let mut edit = crate::project::registration::Edit::begin(root, dir).unwrap();
            edit.data["version"] = serde_json::json!(2);
            fs::write(target, original).unwrap();
            fs::rename(target, &file).unwrap();
            assert!(edit.publish(|| true).is_err());
            assert_eq!(fs::read(&file).unwrap(), original);
            fs::remove_file(file).unwrap();
        });
    }

    #[test]
    fn a_second_writer_cannot_publish_until_the_owner_releases() {
        with_dir(|dir, path| {
            let owner = try_claim(dir, c"claim").unwrap();
            assert_eq!(fs::read_to_string(path).unwrap(), owner.bytes);
            assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
            assert_eq!(
                try_claim(dir, c"claim").err().unwrap().kind(),
                io::ErrorKind::AlreadyExists
            );
            assert!(owner.owns().is_some());
            drop(owner);
            assert!(!path.exists());
            let next = try_claim(dir, c"claim").unwrap();
            assert!(next.owns().is_some());
        });
    }

    #[test]
    fn release_preserves_another_receipt_even_if_the_pid_or_bytes_match() {
        with_dir(|dir, path| {
            for replaced in [false, true] {
                let claim = try_claim(dir, c"claim").unwrap();
                let bytes = if replaced {
                    fs::remove_file(path).unwrap();
                    claim.bytes.clone()
                } else {
                    receipt().unwrap()
                };
                fs::write(path, &bytes).unwrap();
                assert!(claim.owns().is_none());
                drop(claim);
                assert_eq!(fs::read_to_string(path).unwrap(), bytes);
                fs::remove_file(path).unwrap();
            }
        });
    }

    #[test]
    fn replacing_the_parent_does_not_redirect_release() {
        with_dir(|dir, path| {
            let claim = try_claim(dir, c"claim").unwrap();
            let root = path.parent().unwrap();
            let moved = root.with_extension("moved");
            fs::rename(root, &moved).unwrap();
            fs::create_dir(root).unwrap();
            fs::write(path, &claim.bytes).unwrap();
            assert!(dir.check().is_none());
            drop(claim);
            assert!(path.exists());
            fs::remove_file(path).unwrap();
            fs::remove_dir(moved).unwrap();
        });
    }

    #[test]
    fn waiting_writers_only_recover_a_confirmed_dead_owner_under_the_guard() {
        use std::{sync::atomic::AtomicUsize, time::Duration};
        with_dir(|dir, target| {
            let signal = AtomicUsize::new(0);
            let acquire = |duration| wait::acquire(dir, c"claim", &signal, duration);
            let owner = std::process::Command::new("true").spawn().unwrap();
            let pid = owner.id();
            owner.wait_with_output().unwrap();
            let stale = format!("{pid}\n");
            let guard = target.with_added_extension("recovery");
            fs::create_dir(&guard).unwrap();
            fs::write(target, &stale).unwrap();
            assert!(matches!(
                acquire(Duration::ZERO),
                Err(wait::Error::Timeout {
                    recovery_busy: true
                })
            ));
            assert!(guard.exists() && fs::read_to_string(target).unwrap() == stale);
            fs::remove_dir(&guard).unwrap();
            let lease = acquire(Duration::from_secs(2)).ok().unwrap();
            assert!(matches!(
                acquire(Duration::ZERO),
                Err(wait::Error::Timeout {
                    recovery_busy: false
                })
            ));
            assert!(lease.owns().is_some());
            drop(lease);
            for invalid in ["-42\n", "0\n", "", "123\nuncertain\n"] {
                fs::write(target, invalid).unwrap();
                assert!(matches!(
                    acquire(Duration::ZERO),
                    Err(wait::Error::Timeout {
                        recovery_busy: false
                    })
                ));
                assert_eq!(fs::read_to_string(target).unwrap(), invalid);
            }
            fs::remove_file(target).unwrap();
        });
    }
}
