//! A line, including any newline needed to separate it from a torn tail,
//! is always one append. Never split a partial write into another syscall.
use super::{FILE, Record, lock};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};

const ROTATE: u64 = 1024 * 1024;
const LINE: usize = 4096;

fn open(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    let stat = file.metadata()?;
    // SAFETY: getuid takes no arguments and cannot fail.
    if !stat.is_file() || stat.uid() != unsafe { libc::getuid() } || stat.nlink() > 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if stat.mode() & 0o7777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

fn rotate(path: &Path, current: File, len: u64, limit: u64) -> io::Result<File> {
    let stat = current.metadata()?;
    if stat.len() == 0 || stat.len().saturating_add(len) <= limit {
        return Ok(current);
    }
    let named = path.symlink_metadata()?;
    if named.dev() == stat.dev() && named.ino() == stat.ino() {
        let kept = path.with_added_extension("1");
        match kept.symlink_metadata() {
            Ok(m) if !m.is_file() || m.uid() != stat.uid() => {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        fs::rename(path, kept)?;
    }
    open(path)
}

fn write(mut file: &File, line: &[u8]) -> io::Result<()> {
    let size = file.metadata()?.len();
    let mut last = [0; 1];
    let mut recovered = Vec::new();
    let bytes = if size > 0 && (file.read_at(&mut last, size - 1)? != 1 || last[0] != b'\n') {
        recovered.push(b'\n');
        recovered.extend_from_slice(line);
        recovered.as_slice()
    } else {
        line
    };
    if file.write(bytes)? != bytes.len() {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

fn append(
    path: &Path,
    line: &[u8],
    limit: u64,
    wait: Duration,
    before: impl FnOnce(),
) -> io::Result<()> {
    if line.len() >= LINE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let guard = lock::acquire(&path.with_added_extension("lock"), wait)?;
    let mut before = Some(before);
    for _ in 0..3 {
        let mut file = open(path)?;
        if guard.is_some() {
            file = rotate(path, file, line.len() as u64, limit)?;
        }
        if let Some(run) = before.take() {
            run();
        }
        write(&file, line)?;
        // A timed-out writer can race two rotations. A write to an
        // unlinked retired file cannot be seen, so try the current name.
        if guard.is_some() || file.metadata()?.nlink() > 0 {
            return Ok(());
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

pub(super) fn record(home: &Path, record: &Record) -> io::Result<()> {
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(home)?;
    let wait = if record.outcome == "interrupted" {
        Duration::ZERO
    } else {
        Duration::from_secs(2)
    };
    append(&home.join(FILE), &line, ROTATE, wait, || {})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    const WAIT: Duration = Duration::from_secs(2);

    fn fixture(run: impl FnOnce(&Path)) {
        let path = std::env::temp_dir().join(format!(
            "hack-log-{}-{}",
            std::process::id(),
            getrandom::u64().unwrap()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        run(&path.join(FILE));
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn rotate_only_the_held_private_file_and_separate_torn_lines() {
        fixture(|path| {
            fs::write(path, b"torn").unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o754)).unwrap();
            append(path, b"next\n", 20, WAIT, || {}).unwrap();
            assert_eq!(fs::read(path).unwrap(), b"torn\nnext\n");
            fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
            append(path, b"record\n", 15, WAIT, || {}).unwrap();
            let kept = path.with_added_extension("1");
            assert_eq!(fs::read(&kept).unwrap(), b"torn\nnext\n");
            assert_eq!(fs::read(path).unwrap(), b"record\n");
            for f in [path, &kept] {
                assert_eq!(f.metadata().unwrap().mode() & 0o7777, 0o600);
            }
            assert!(append(path, &vec![b'x'; LINE], 1, WAIT, || {}).is_err());
            fs::remove_file(path).unwrap();
            symlink(&kept, path).unwrap();
            assert!(append(path, b"hidden\n", 1, WAIT, || {}).is_err());
            assert_eq!(fs::read(&kept).unwrap(), b"torn\nnext\n");
            assert!(!path.with_added_extension("lock").exists());
        });
    }

    #[test]
    fn a_timeout_never_rotates_or_releases_another_owner_and_retries_unlinked_writes() {
        fixture(|path| {
            let lock = path.with_added_extension("lock");
            let held = lock::acquire(&lock, WAIT).unwrap().unwrap();
            let receipt = fs::read(&lock).unwrap();
            fs::write(path, b"before\n").unwrap();
            let kept = path.with_added_extension("1");
            append(path, b"appended\n", 1, Duration::ZERO, || {
                assert!(!kept.exists());
                fs::rename(path, &kept).unwrap();
                fs::write(path, b"rotated\n").unwrap();
                fs::rename(path, &kept).unwrap();
            })
            .unwrap();
            assert_eq!(fs::read(path).unwrap(), b"appended\n");
            assert_eq!(fs::read(&kept).unwrap(), b"rotated\n");
            assert_eq!(fs::read(&lock).unwrap(), receipt);
            // A replaced name with the very same bytes still belongs
            // to the successor. The old descriptor prevents inode reuse.
            fs::remove_file(&lock).unwrap();
            fs::write(&lock, &receipt).unwrap();
            drop(held);
            assert_eq!(fs::read(&lock).unwrap(), receipt);
        });
    }

    #[test]
    fn a_dead_owner_is_recovered_only_with_an_exclusive_recovery_directory() {
        fixture(|path| {
            let lock = path.with_added_extension("lock");
            let recovering = lock.with_added_extension("recovery");
            let mut child = std::process::Command::new("/bin/sh")
                .env_clear()
                .args(["-c", "exit 0"])
                .spawn()
                .unwrap();
            let pid = child.id();
            child.wait().unwrap();
            fs::write(&lock, format!("{pid}\n")).unwrap();
            fs::set_permissions(&lock, fs::Permissions::from_mode(0o600)).unwrap();
            fs::create_dir(&recovering).unwrap();
            assert!(lock::acquire(&lock, Duration::ZERO).unwrap().is_none());
            assert_eq!(fs::read_to_string(&lock).unwrap(), format!("{pid}\n"));
            fs::remove_dir(&recovering).unwrap();
            let acquired = lock::acquire(&lock, WAIT).unwrap().unwrap();
            assert!(!recovering.exists());
            drop(acquired);
            assert!(!lock.exists());
        });
    }

    #[test]
    fn concurrent_clients_append_complete_unique_lines() {
        fixture(|path| {
            let count = 8;
            let barrier = std::sync::Barrier::new(count);
            std::thread::scope(|scope| {
                for n in 0..count {
                    let gate = &barrier;
                    scope.spawn(move || {
                        gate.wait();
                        append(
                            path,
                            format!("{n} {}\n", "*".repeat(3900)).as_bytes(),
                            ROTATE,
                            WAIT,
                            || {},
                        )
                        .unwrap();
                    });
                }
            });
            let lines = fs::read_to_string(path).unwrap();
            let mut found: Vec<_> = lines.lines().collect();
            found.sort();
            let expected: Vec<_> = (0..count)
                .map(|n| format!("{n} {}", "*".repeat(3900)))
                .collect();
            assert_eq!(found, expected);
            assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        });
    }
}
