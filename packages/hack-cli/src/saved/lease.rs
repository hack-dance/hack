//! Cross-client directory leases. Keep the exact directory and owner open
//! until release. Recovery is a separate operation and never happens here.
use super::*;
use crate::process::{Task, uuid};
use std::{
    ffi::{CStr, CString},
    io::Write,
    os::fd::AsRawFd,
    process::Command,
    sync::atomic::AtomicUsize,
    time::Duration,
};

pub(super) fn inspect(program: &str, args: &[&str], signal: &AtomicUsize) -> Option<String> {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .args(args);
    let bytes = Task::inspect(&mut cmd, signal, Duration::from_secs(3))?;
    let line = std::str::from_utf8(&bytes).ok()?.trim();
    (!line.contains(['\r', '\n']) && line.len() <= 1024).then(|| line.to_string())
}

pub(super) fn boot(signal: &AtomicUsize) -> Option<String> {
    let value = if cfg!(target_os = "macos") {
        inspect("/usr/sbin/sysctl", &["-n", "kern.bootsessionuuid"], signal)?.to_ascii_lowercase()
    } else {
        let mut text = String::new();
        open(Path::new("/proc/sys/kernel/random/boot_id"), 0)?
            .take(128)
            .read_to_string(&mut text)
            .ok()?;
        text.trim().to_owned()
    };
    valid_boot(&value).then_some(value)
}

fn valid_boot(value: &str) -> bool {
    let mut parts = value.split('-');
    [8, 4, 4, 4, 12]
        .into_iter()
        .all(|n| parts.next().is_some_and(|p| live_stop::hex(p, n)))
        && parts.next().is_none()
        && value.bytes().any(|c| c != b'0' && c != b'-')
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Owner {
    version: u8,
    token: String,
    pid: u32,
    uid: u32,
    boot_id: String,
    birth: String,
}

impl Owner {
    fn capture(signal: &AtomicUsize) -> Option<Self> {
        let pid = std::process::id();
        let row = inspect(
            "/bin/ps",
            &["-p", &pid.to_string(), "-o", "uid=,lstart="],
            signal,
        )?;
        let mut words = row.split_ascii_whitespace();
        let uid = words.next()?.parse::<u32>().ok()?;
        let birth = words.collect::<Vec<_>>().join(" ");
        // SAFETY: getuid takes no arguments.
        if uid != unsafe { libc::getuid() } || !live_stop::valid_birth(&birth) {
            return None;
        }
        Some(Self {
            version: 1,
            token: uuid().ok()?.replace('-', ""),
            pid,
            uid,
            boot_id: boot(signal)?,
            birth,
        })
    }
}

/// Pin the published writer record without acquiring or recovering its lease.
/// This identifies a stable owner file. It does not prove process liveness.
pub(super) fn observe_mutation(path: &Path) -> Option<(Directory, Record)> {
    let dir = Directory::hold(path, true)?;
    let record = Record::read(&path.join("owner"), 1024)?;
    let owner: Owner = serde_json::from_slice(record.contents()).ok()?;
    if owner.version != 1
        || !live_stop::hex(&owner.token, 32)
        || owner.pid == 0
        || owner.uid != record.observed().uid()
        || !valid_boot(&owner.boot_id)
        || !live_stop::valid_birth(&owner.birth)
    {
        return None;
    }
    dir.check()?;
    Some((dir, record))
}

impl Record {
    /// Publish only into an empty slot under a held private directory.
    pub(crate) fn create(dir: &Directory, name: &CStr, bytes: &[u8], limit: usize) -> Option<Self> {
        if !dir.private || bytes.is_empty() || bytes.len() > limit {
            return None;
        }
        dir.check()?;
        let path = dir.path.join(name.to_str().ok()?);
        let mut file = dir
            .file(name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)
            .ok()?;
        file.write_all(bytes).ok()?;
        file.sync_all().ok()?;
        dir.file.sync_all().ok()?;
        dir.check()?;
        let saved = Self::read(&path, limit)?;
        (saved.bytes == bytes
            && dir.names(name, &file.metadata().ok()?)
            && Id::from(&saved.before) == Id::from(&file.metadata().ok()?))
        .then_some(saved)
    }

    pub(crate) fn retire(&self, dir: &Directory) -> Option<()> {
        dir.check()?;
        if !dir.private || self.path.parent()? != dir.path {
            return None;
        }
        let name = CString::new(self.path.file_name()?.to_str()?).ok()?;
        self.unchanged()?;
        if !dir.names(&name, &self.before) {
            return None;
        }
        // SAFETY: A checked single filename and pinned directory.
        if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } != 0 {
            return None;
        }
        dir.file.sync_all().ok()?;
        dir.check()?;
        absent(&self.path).then_some(())
    }
}

pub(crate) struct Lease {
    parent: Directory,
    name: CString,
    dir: Directory,
    owner: Record,
    recovery: PathBuf,
    released: bool,
}

impl Lease {
    pub(super) fn acquire(parent: &Directory, stem: &str, signal: &AtomicUsize) -> Option<Self> {
        Self::open(parent, stem, &format!("{stem}.recovery"), signal)
    }
    /// The retained Compose store uses a directory-wide recovery claim.
    /// Named run stores instead use a sibling claim per instance.
    pub(crate) fn mutation(parent: &Directory, signal: &AtomicUsize) -> Option<Self> {
        Self::open(parent, "mutation", "recovery.lock", signal)
    }
    fn open(parent: &Directory, stem: &str, recovery: &str, signal: &AtomicUsize) -> Option<Self> {
        if !parent.private || stem.is_empty() || stem.contains('/') {
            return None;
        }
        let name = CString::new(format!("{stem}.lock")).ok()?;
        let path = parent.path.join(name.to_str().ok()?);
        let recovery = parent.path.join(recovery);
        let owner = serde_json::to_vec(&Owner::capture(signal)?).ok()?;
        parent.check()?;
        let held = Directory::hold(&parent.path, true)?;
        if held.id != parent.id || !absent(&recovery) {
            return None;
        }
        // SAFETY: The name has one component. EEXIST is always a loss.
        if unsafe { libc::mkdirat(held.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
            return None;
        }
        let dir = Directory::hold(&path, true)?;
        held.check()?;
        let owner = Record::create(&dir, c"owner", &owner, 1024)?;
        let lease = Self {
            parent: held,
            name,
            dir,
            owner,
            recovery,
            released: false,
        };
        lease.check()?;
        Some(lease)
    }

    pub(crate) fn check(&self) -> Option<()> {
        if self.released || !absent(&self.recovery) {
            return None;
        }
        self.parent.check()?;
        self.dir.check()?;
        self.owner.unchanged()
    }

    /// Preserve the dead owner's identity for the recovery reader.
    pub(super) fn retain(&mut self) {
        self.released = true;
    }

    pub(crate) fn release(&mut self) -> Option<()> {
        self.check()?;
        self.released = true;
        let mut entries = std::fs::read_dir(&self.dir.path).ok()?;
        if entries.next()?.ok()?.file_name() != "owner" || entries.next().is_some() {
            return None;
        }
        self.owner.retire(&self.dir)?;
        self.parent.check()?;
        self.dir.check()?;
        if !self
            .parent
            .names(&self.name, &self.dir.file.metadata().ok()?)
        {
            return None;
        }
        // SAFETY: Removing the checked empty directory, never its contents.
        if unsafe {
            libc::unlinkat(
                self.parent.as_raw_fd(),
                self.name.as_ptr(),
                libc::AT_REMOVEDIR,
            )
        } != 0
        {
            return None;
        }
        self.parent.file.sync_all().ok()?;
        self.parent.check()
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        if !self.released {
            let _ = self.release();
        }
    }
}

#[test]
fn observing_a_stop_does_not_own_or_release_the_writer() {
    let (_fixture, _, home) = super::direct::tests::fixture();
    let parent = Directory::hold(&home, true).unwrap();
    let mut writer = Lease::mutation(&parent, &AtomicUsize::new(0)).unwrap();
    let path = home.join("mutation.lock");
    let (dir, record) = observe_mutation(&path).unwrap();
    assert!(writer.check().is_some());
    drop((dir, record));
    writer.check().unwrap();
    let (dir, record) = observe_mutation(&path).unwrap();
    writer.release().unwrap();
    assert!(dir.check().is_none() && record.unchanged().is_none());
    assert!(observe_mutation(&path).is_none());
}

#[test]
fn an_invalid_writer_file_is_not_a_status_snapshot() {
    use std::os::unix::fs::DirBuilderExt;
    let (_fixture, _, home) = super::direct::tests::fixture();
    let path = home.join("mutation.lock");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .unwrap();
    let parent = Directory::hold(&path, true).unwrap();
    assert!(observe_mutation(&path).is_none());
    let record = Record::create(&parent, c"owner", b"{}", 1024).unwrap();
    assert!(observe_mutation(&path).is_none());
    record.unchanged().unwrap();
}
