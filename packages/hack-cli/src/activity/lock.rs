//! Cooperate with the existing activity writer's projects-registry-lock
//! protocol. A flock on the log would not exclude a simultaneous rotation.
//! A live, reused or uncertain PID never permits recovery.
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{
    process::uuid,
    registry_lock::{no_links, pid, receipt, same},
};

fn create(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
}

fn unlink_if_named(path: &Path, held: &File) {
    if let (Ok(a), Ok(b)) = (held.metadata(), path.symlink_metadata())
        && same(&a, &b)
    {
        let _ = fs::remove_file(path);
    }
}

fn owner(path: &Path) -> Option<(File, String, i32)> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    let info = file.metadata().ok()?;
    // SAFETY: getuid takes no arguments and has no failure return.
    if !info.is_file()
        || info.uid() != unsafe { libc::getuid() }
        || info.mode() & 0o022 != 0
        || !(1..=128).contains(&info.len())
    {
        return None;
    }
    let mut text = String::new();
    Read::by_ref(&mut file)
        .take(129)
        .read_to_string(&mut text)
        .ok()?;
    let pid = pid(&text)?;
    if text.len() as u64 != info.len()
        || file.metadata().ok()?.len() != info.len()
        || !same(&info, &path.symlink_metadata().ok()?)
    {
        return None;
    }
    Some((file, text, pid))
}

fn release(path: &Path, held: &File, bytes: &str) {
    if let Some((_pin, latest, _)) = owner(path)
        && latest == bytes
    {
        unlink_if_named(path, held);
    }
}

fn deceased(path: &Path) -> Option<(File, String)> {
    let (file, text, pid) = owner(path)?;
    // SAFETY: signal zero only inspects the positive PID just validated.
    let result = unsafe { libc::kill(pid, 0) };
    (result == -1 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
        .then_some((file, text))
}

fn recover(path: &Path) -> io::Result<()> {
    if deceased(path).is_none() {
        return Ok(());
    }
    let guard = path.with_added_extension("recovery");
    match fs::DirBuilder::new().mode(0o700).create(&guard) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        other => other?,
    }
    // The observation before acquiring the guard never authorizes unlink.
    if let Some((held, text)) = deceased(path) {
        release(path, &held, &text);
    }
    fs::remove_dir(guard)
}

/// Some filesystems without hard links reuse an inode number for every
/// empty file. Also check the file currently at the reserved name.
fn reserved(path: &Path, held: &Metadata) -> bool {
    path.symlink_metadata()
        .is_ok_and(|current| current.is_file() && current.len() == 0 && same(&current, held))
}

fn publish(source: &Path, path: &Path) -> io::Result<()> {
    match fs::hard_link(source, path) {
        Err(e) if no_links(&e) => {
            // Filesystems without hard links reserve the name exclusively.
            // A crash can leave an empty, unclaimable reservation.
            let reserve = create(path)?;
            let stat = reserve.metadata()?;
            if !reserved(path, &stat) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            if let Err(e) = fs::rename(source, path) {
                if reserved(path, &stat) {
                    let _ = fs::remove_file(path);
                }
                return Err(e);
            }
            Ok(())
        }
        result => result,
    }
}

pub(super) struct Guard {
    file: File,
    bytes: String,
    path: PathBuf,
}
impl Drop for Guard {
    fn drop(&mut self) {
        release(&self.path, &self.file, &self.bytes);
    }
}

/// Only a timeout (Ok(None)) admits a single unlocked append. Other errors
/// end recording for this command. The journal never decides its exit code.
pub(super) fn acquire(path: &Path, wait: Duration) -> io::Result<Option<Guard>> {
    let stage = path.with_added_extension(format!("{}.owner", uuid()?));
    let bytes = receipt()?;
    let mut file = create(&stage)?;
    let result = (|| {
        file.write_all(bytes.as_bytes())?;
        let start = Instant::now();
        loop {
            match publish(&stage, path) {
                Ok(()) => {
                    if !same(&file.metadata()?, &path.symlink_metadata()?) {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    return Ok(true);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => recover(path)?,
                Err(e) => return Err(e),
            }
            let Some(left) = wait.checked_sub(start.elapsed()) else {
                return Ok(false);
            };
            std::thread::sleep(left.min(Duration::from_millis(
                25 + u64::from(std::process::id() % 75),
            )));
        }
    })();
    unlink_if_named(&stage, &file);
    Ok(result?.then(|| Guard {
        file,
        bytes,
        path: path.into(),
    }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_filled_or_replaced_reservation_must_survive_cleanup() {
        use super::*;
        let path = std::env::temp_dir().join(uuid().unwrap());
        let mut held = create(&path).unwrap();
        let original = held.metadata().unwrap();
        assert!(reserved(&path, &original));
        held.write_all(b"another writer").unwrap();
        assert!(!reserved(&path, &original));
        fs::remove_file(&path).unwrap();
        assert!(!reserved(&path, &original));
        let other = create(&path).unwrap();
        if !same(&original, &other.metadata().unwrap()) {
            assert!(!reserved(&path, &original));
        }
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn only_a_complete_positive_owner_receipt_can_be_recovered() {
        use super::pid;
        assert_eq!(pid("123\n"), Some(123));
        assert_eq!(pid(&format!("42\n{}\n", super::uuid().unwrap())), Some(42));
        for invalid in [
            "0\n",
            "-1\n",
            "1",
            "01\n",
            "1\n\n",
            "1\nwrong\n",
            "4294967295\n",
        ] {
            assert_eq!(pid(invalid), None);
        }
    }
}
