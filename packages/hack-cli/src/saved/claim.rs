//! A project lock is a private directory. Every frontend creates it to take the
//! lock and removes it to release the lock, so an existing one always refuses.
//!
//! A directory alone cannot show that its owner was killed. A claim that covers all
//! of its work therefore also holds a kernel lock on the directory and says so in an
//! extended attribute. The kernel drops that lock with the last process that shares
//! it. Only a marked directory without a kernel lock is known to be abandoned. One
//! without a mark can belong to any live frontend, and nothing here removes it.
//!
//! The directory itself stays empty. One `rmdir` ends the lock together with its mark,
//! and fails if anyone has put something there.
use super::{Directory, Id, absent};
use serde::{Deserialize, Serialize};
use std::{
    ffi::{CStr, CString},
    io,
    os::fd::AsRawFd,
    path::Path,
    process::Command,
    time::UNIX_EPOCH,
};

const MARK: &CStr = c"user.hack.project-lock";
const UNCOVERED: &CStr = c"user.hack.project-lock.uncovered";
const LIMIT: usize = 512;

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Mark {
    version: u8,
    // A kernel lock says nothing about a holder under another kernel: before a
    // reboot, or on another machine that shares this directory.
    boot_id: String,
    name: String,
    // A copied or restored mark proves nothing about the directory that it is on. An
    // inode number can be used again, but not with the same creation time.
    directory: Id,
    created: (u64, u32),
}

impl Mark {
    fn of(dir: &Directory, name: &str) -> Option<Self> {
        let info = dir.file.metadata().ok()?;
        let created = info.created().ok()?.duration_since(UNIX_EPOCH).ok()?;
        Some(Self {
            version: 1,
            boot_id: boot()?,
            name: name.into(),
            directory: Id::from(&info),
            created: (created.as_secs(), created.subsec_nanos()),
        })
    }
}

#[cfg(target_os = "macos")]
fn boot() -> Option<String> {
    let mut bytes = [0u8; 64];
    let mut length = bytes.len();
    // SAFETY: a read-only query with a writable buffer of the given size.
    let status = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            bytes.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    let text = CStr::from_bytes_until_nul(&bytes).ok()?.to_str().ok()?;
    (status == 0 && text.len() == 36).then(|| text.to_owned())
}

#[cfg(target_os = "linux")]
fn boot() -> Option<String> {
    let text = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let text = text.trim();
    (text.len() == 36).then(|| text.to_owned())
}

/// Add an attribute that must not exist yet.
fn set(dir: &Directory, name: &CStr, value: &[u8]) -> io::Result<()> {
    let (fd, data) = (dir.as_raw_fd(), value.as_ptr().cast());
    // SAFETY: the held directory owns the descriptor, and the value is only read.
    #[cfg(target_os = "macos")]
    let result =
        unsafe { libc::fsetxattr(fd, name.as_ptr(), data, value.len(), 0, libc::XATTR_CREATE) };
    #[cfg(target_os = "linux")]
    let result =
        unsafe { libc::fsetxattr(fd, name.as_ptr(), data, value.len(), libc::XATTR_CREATE) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The caller must check the result.
fn unset(dir: &Directory, name: &CStr) {
    #[cfg(test)]
    if FAULT.get() == Some(Fault::Remove) {
        return;
    }
    // SAFETY: the held directory owns the descriptor.
    #[cfg(target_os = "macos")]
    unsafe {
        libc::fremovexattr(dir.as_raw_fd(), name.as_ptr(), 0)
    };
    #[cfg(target_os = "linux")]
    unsafe {
        libc::fremovexattr(dir.as_raw_fd(), name.as_ptr())
    };
}

/// `None` is an attribute that cannot be read, which is not a missing one.
fn get(dir: &Directory, name: &CStr) -> Option<Option<Vec<u8>>> {
    #[cfg(test)]
    if FAULT.get() == Some(Fault::Read) {
        return None;
    }
    #[cfg(target_os = "macos")]
    const MISSING: i32 = libc::ENOATTR;
    #[cfg(target_os = "linux")]
    const MISSING: i32 = libc::ENODATA;
    let mut value = vec![0u8; LIMIT];
    let (fd, data) = (dir.as_raw_fd(), value.as_mut_ptr().cast());
    // SAFETY: the held directory owns the descriptor, and the buffer has LIMIT bytes.
    #[cfg(target_os = "macos")]
    let size = unsafe { libc::fgetxattr(fd, name.as_ptr(), data, LIMIT, 0, 0) };
    #[cfg(target_os = "linux")]
    let size = unsafe { libc::fgetxattr(fd, name.as_ptr(), data, LIMIT) };
    match usize::try_from(size) {
        Ok(size) => {
            value.truncate(size);
            Some(Some(value))
        }
        Err(_) => (io::Error::last_os_error().raw_os_error() == Some(MISSING)).then_some(None),
    }
}

/// What the file system refuses to this test thread.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Fault {
    Read,
    Mark,
    Rename,
    Remove,
}
#[cfg(test)]
thread_local! {
    pub(crate) static FAULT: std::cell::Cell<Option<Fault>> = const { std::cell::Cell::new(None) };
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Holder {
    /// A process that shares the claim still runs.
    Working,
    /// Nothing shows whether the owner still runs.
    Unknown,
}

fn kernel_lock(dir: &Directory) -> io::Result<()> {
    // SAFETY: the held directory owns this descriptor.
    if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

enum Published {
    Claim(Claim),
    Taken,
    Unsupported,
}

pub(crate) struct Claim {
    dir: Directory,
    mark: Option<Vec<u8>>,
}

impl Claim {
    /// Only an existing entry is contention. `covered` promises that every process
    /// that acts under this claim shares its descriptor until it exits.
    pub(crate) fn take(parent: &Directory, name: &str, covered: bool) -> Option<Option<Self>> {
        if covered {
            if !absent(&parent.path().join(name)) {
                parent.check()?;
                return Some(None);
            }
            match Self::publish(parent, name)? {
                Published::Claim(claim) => return Some(Some(claim)),
                Published::Taken => return Some(None),
                Published::Unsupported => {}
            }
        }
        Some(
            parent
                .claim_child(name)?
                .map(|dir| Self { dir, mark: None }),
        )
    }

    /// Take the lock only with a mark. Recovery uses this, so that a kill during recovery
    /// cannot leave a lock that is harder to settle than the one it found.
    pub(crate) fn take_marked(parent: &Directory, name: &str) -> Option<Self> {
        absent(&parent.path().join(name)).then_some(())?;
        match Self::publish(parent, name)? {
            Published::Claim(claim) => Some(claim),
            Published::Taken | Published::Unsupported => None,
        }
    }

    /// Prepare the marked directory under a private name and give it the lock's name in
    /// one exclusive step. No other frontend, and no kill, can meet the lock without its
    /// mark. The claim is an ordinary one where the file system lacks kernel locks,
    /// attributes, creation times or exclusive renames.
    fn publish(parent: &Directory, name: &str) -> Option<Published> {
        let target = CString::new(name).ok()?;
        let private = format!("{}.pending", crate::process::uuid().ok()?);
        let stage = CString::new(private.as_str()).ok()?;
        parent.create_child(&stage).ok()?;
        let mut dir = Directory::hold(&parent.path().join(private), true)?;
        let mark = Self::mark(&dir, name);
        let moved = match mark {
            #[cfg(test)]
            Some(_) if FAULT.get() == Some(Fault::Rename) => Err(io::ErrorKind::Unsupported.into()),
            Some(_) => parent.move_exclusive(&stage, parent, &target),
            None => Err(io::ErrorKind::Unsupported.into()),
        };
        if let Err(error) = moved {
            // Nobody else knows this name, so a failure here leaves only litter.
            let _ = parent.retire_child(&dir);
            return Some(if error.kind() == io::ErrorKind::AlreadyExists {
                Published::Taken
            } else {
                Published::Unsupported
            });
        }
        // The descriptor is the same one. Only its name changed.
        dir.path = parent.path().join(name);
        let claim = Self { dir, mark };
        claim.check()?;
        parent.sync().ok()?;
        Some(Published::Claim(claim))
    }

    /// The kernel lock comes first, so a mark is never visible without one. The mark is
    /// not synced, because it is worthless after a crash of the host.
    fn mark(dir: &Directory, name: &str) -> Option<Vec<u8>> {
        #[cfg(test)]
        if FAULT.get() == Some(Fault::Mark) {
            return None;
        }
        kernel_lock(dir).ok()?;
        let bytes = serde_json::to_vec(&Mark::of(dir, name)?).ok()?;
        set(dir, MARK, &bytes).ok()?;
        (get(dir, MARK)?.as_ref() == Some(&bytes)).then_some(bytes)
    }

    pub(crate) fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(crate) fn check(&self) -> Option<()> {
        self.dir.check()?;
        match &self.mark {
            Some(mark) => (get(&self.dir, MARK)?.as_ref() == Some(mark)).then_some(()),
            None => Some(()),
        }
    }

    /// Withdraw the promise before work that no descriptor can cover, such as a
    /// lifecycle command. This adds a second attribute that lasts as long as the
    /// directory, so putting the mark back cannot restore the promise. The mark goes
    /// too, so losing the second attribute cannot restore it either.
    pub(crate) fn uncover(&mut self) -> Option<()> {
        self.check()?;
        if self.mark.is_some() {
            set(&self.dir, UNCOVERED, b"1").ok()?;
            unset(&self.dir, MARK);
            self.mark = None;
            get(&self.dir, MARK)?.is_none().then_some(())?;
        }
        self.dir.check()
    }

    pub(crate) fn retire(&self, parent: &Directory) -> Option<()> {
        self.check()?;
        parent.retire_child(&self.dir)
    }

    /// Let a runtime request keep the claim until it exits.
    pub(crate) fn share(&self, command: &mut Command) {
        if self.mark.is_some() {
            hack_runtime_core::provider::claim::share(command, self.dir.as_raw_fd());
        }
    }

    /// The exact proof on the directory that has this name now, and nothing else in it.
    fn proven(&self, name: &str) -> Option<()> {
        self.check()?;
        let mark: Mark = serde_json::from_slice(self.mark.as_ref()?).ok()?;
        (mark == Mark::of(&self.dir, name)? && get(&self.dir, UNCOVERED)?.is_none())
            .then_some(())?;
        std::fs::read_dir(self.path())
            .ok()?
            .next()
            .is_none()
            .then_some(())?;
        self.check()
    }

    fn marked(parent: &Directory, name: &str) -> Option<Self> {
        let dir = Directory::hold(&parent.path().join(name), true)?;
        let mark = Some(get(&dir, MARK)??);
        let claim = Self { dir, mark };
        claim.proven(name)?;
        Some(claim)
    }

    /// Take over a marked claim that no process shares any more. This holds the
    /// kernel lock, so only one frontend can win. Dropping it changes nothing.
    pub(crate) fn abandoned(parent: &Directory, name: &str) -> Option<Self> {
        parent.check()?;
        Self::marked(parent, name)?.take_over(parent, name)
    }

    /// The name can have moved on since the mark was read: released, settled by
    /// another frontend, or taken again. The kernel lock is on the directory that was
    /// read, so accept it only while the name still leads to that directory.
    fn take_over(self, parent: &Directory, name: &str) -> Option<Self> {
        kernel_lock(&self.dir).ok()?;
        self.proven(name)?;
        parent.check()?;
        Some(self)
    }

    /// Why an existing claim refuses. This is for the message only.
    pub(crate) fn holder(parent: &Directory, name: &str) -> Option<Holder> {
        if absent(&parent.path().join(name)) {
            return None;
        }
        Some(
            match Self::marked(parent, name).map(|claim| kernel_lock(&claim.dir)) {
                Some(Err(error)) if error.kind() == io::ErrorKind::WouldBlock => Holder::Working,
                _ => Holder::Unknown,
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn covered(&self) -> bool {
        self.mark.is_some()
    }
}

#[cfg(test)]
mod tests;
