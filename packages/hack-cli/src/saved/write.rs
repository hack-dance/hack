//! Local metadata and host receipts use one held parent for creation,
//! validation and replacement. A reader never observes a partial document.
use super::Directory;
use crate::process::uuid;
use std::{
    ffi::{CStr, CString},
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, PermissionsExt},
    },
};

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn component(name: &CStr) -> io::Result<()> {
    let bytes = name.to_bytes();
    if bytes.is_empty() || bytes == b"." || bytes == b".." || bytes.contains(&b'/') {
        return Err(invalid());
    }
    Ok(())
}

enum Mode {
    Private,
    Secret { new: bool },
    NewRecord,
    PublicBind { new: bool },
    Shared(Option<(u32, u32)>),
    NewShared,
}

impl Directory {
    /// Move a pinned directory entry without replacing a late arrival.
    /// Both arguments are single components relative to held directories.
    pub(crate) fn move_exclusive(&self, source: &CStr, to: &Self, target: &CStr) -> io::Result<()> {
        self.rename(source, to, target, false)
    }

    /// Exchange a staged replacement and an existing name. Keep the
    /// previous inode at the staging name, including any in-flight writes.
    pub(crate) fn exchange(&self, source: &CStr, to: &Self, target: &CStr) -> io::Result<()> {
        self.rename(source, to, target, true)
    }

    fn rename(&self, source: &CStr, to: &Self, target: &CStr, exchange: bool) -> io::Result<()> {
        component(source)?;
        component(target)?;
        self.check().and_then(|()| to.check()).ok_or_else(invalid)?;
        // SAFETY: both file descriptors are live and both names are
        // validated C strings. The kernel arbitrates exclusive creation.
        #[cfg(target_os = "linux")]
        let result = unsafe {
            libc::renameat2(
                self.as_raw_fd(),
                source.as_ptr(),
                to.as_raw_fd(),
                target.as_ptr(),
                if exchange {
                    libc::RENAME_EXCHANGE
                } else {
                    libc::RENAME_NOREPLACE
                },
            )
        };
        #[cfg(target_os = "macos")]
        let result = unsafe {
            libc::renameatx_np(
                self.as_raw_fd(),
                source.as_ptr(),
                to.as_raw_fd(),
                target.as_ptr(),
                if exchange {
                    libc::RENAME_SWAP
                } else {
                    libc::RENAME_EXCL
                },
            )
        };
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let result = -1;
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Create a new private child. An existing directory is a collision,
    /// even if it appears empty and has the expected owner.
    pub(crate) fn create_child(&self, name: &CStr) -> io::Result<()> {
        self.mkdir(name, 0o700)
    }

    /// Git's shared metadata follows the caller's umask, unlike private state.
    pub(crate) fn create_git_info(&self) -> io::Result<()> {
        self.mkdir(c"info", 0o755)
    }

    fn mkdir(&self, name: &CStr, mode: libc::mode_t) -> io::Result<()> {
        component(name)?;
        self.check().ok_or_else(invalid)?;
        // SAFETY: the directory descriptor is held and name is one component.
        if unsafe { libc::mkdirat(self.as_raw_fd(), name.as_ptr(), mode) } < 0 {
            return Err(io::Error::last_os_error());
        }
        self.check().ok_or_else(invalid)
    }
    pub(crate) fn ensure_child(&self, name: &CStr) -> io::Result<()> {
        match self.create_child(name) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => self.check().ok_or_else(invalid),
            other => other,
        }
    }

    pub(crate) fn file(&self, name: &CStr, flags: i32) -> io::Result<File> {
        self.open_file(name, flags, 0o600)
    }

    fn open_file(&self, name: &CStr, flags: i32, mode: libc::c_int) -> io::Result<File> {
        component(name)?;
        let flags = flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY;
        // SAFETY: the directory is held, the name is a single NUL-terminated
        // component, and the variadic mode argument is promoted to int.
        let fd = unsafe { libc::openat(self.as_raw_fd(), name.as_ptr(), flags, mode) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: openat gave us a new, owned descriptor.
        let file = unsafe { File::from_raw_fd(fd) };
        let m = file.metadata()?;
        // SAFETY: getuid has no preconditions.
        if !m.is_file()
            || m.uid() != unsafe { libc::getuid() }
            || m.nlink() != 1
            || m.mode() & 0o022 != 0
        {
            return Err(invalid());
        }
        Ok(file)
    }

    /// Identity check for staging names, including the short interval when
    /// an exclusive hard link points to the same inode as the staging file.
    pub(crate) fn names(&self, name: &CStr, file: &std::fs::Metadata) -> bool {
        if component(name).is_err() {
            return false;
        }
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: a held parent, one name and writable stat storage.
        if unsafe {
            libc::fstatat(
                self.as_raw_fd(),
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } != 0
        {
            return false;
        }
        // SAFETY: fstatat succeeded above.
        let st = unsafe { st.assume_init() };
        // Darwin and Linux use different widths and signedness for dev_t.
        #[allow(clippy::unnecessary_cast)]
        let id = (st.st_dev as u64, st.st_ino as u64);
        id == (file.dev(), file.ino())
    }

    /// Keep the staging name until its inode has been journaled. This
    /// protocol needs a hard link and may never fall back to replacement.
    pub(crate) fn link_exclusive(
        &self,
        source: &CStr,
        to: &Self,
        name: &CStr,
        file: &std::fs::Metadata,
    ) -> io::Result<()> {
        component(source)?;
        component(name)?;
        self.check().and_then(|()| to.check()).ok_or_else(invalid)?;
        if !self.names(source, file) {
            return Err(invalid());
        }
        // SAFETY: The descriptors are pinned and both names are components.
        if unsafe {
            libc::linkat(
                self.as_raw_fd(),
                source.as_ptr(),
                to.as_raw_fd(),
                name.as_ptr(),
                0,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Publish a complete owner receipt without ever replacing a winner.
    /// Filesystems without hard links reserve the target exclusively first.
    pub(crate) fn publish_exclusive(
        &self,
        stage: &CStr,
        target: &CStr,
        file: &File,
    ) -> io::Result<()> {
        self.publish_from(self, stage, target, file)
    }

    fn publish_from(
        &self,
        source: &Directory,
        stage: &CStr,
        target: &CStr,
        file: &File,
    ) -> io::Result<()> {
        component(stage)?;
        component(target)?;
        self.check().ok_or_else(invalid)?;
        source.check().ok_or_else(invalid)?;
        if !source.names(stage, &file.metadata()?) {
            return Err(invalid());
        }
        let dir = self.as_raw_fd();
        // SAFETY: both parent descriptors and component names are held.
        if unsafe { libc::linkat(source.as_raw_fd(), stage.as_ptr(), dir, target.as_ptr(), 0) } == 0
        {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if !crate::registry_lock::no_links(&error) {
            return Err(error);
        }
        let reserve = self.file(target, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY)?;
        let reserved = || {
            reserve
                .metadata()
                .is_ok_and(|m| m.len() == 0 && self.names(target, &m))
        };
        if !reserved() {
            return Err(invalid());
        }
        // SAFETY: both checked names are relative to the held directories.
        if unsafe { libc::renameat(source.as_raw_fd(), stage.as_ptr(), dir, target.as_ptr()) } != 0
        {
            let err = io::Error::last_os_error();
            if reserved() {
                self.unlink(target);
            }
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn unlink(&self, name: &CStr) {
        if component(name).is_ok() {
            // SAFETY: the descriptor stays pinned and no component is followed.
            unsafe {
                libc::unlinkat(self.as_raw_fd(), name.as_ptr(), 0);
            }
        }
    }

    /// Check the prior record just before publishing. This detects an
    /// observed competing update, but does not lock out concurrent writers.
    pub(crate) fn replace(
        &self,
        target: &CStr,
        bytes: &[u8],
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        self.replace_mode(target, bytes, Mode::Private, validate)
    }

    /// Flush the private contents before publishing a key or encrypted store.
    /// Initial creation cannot replace another writer that won the pathname.
    pub(crate) fn publish_secret(
        &self,
        target: &CStr,
        bytes: &[u8],
        new: bool,
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        self.replace_mode(target, bytes, Mode::Secret { new }, validate)
    }

    /// A concurrent journal reader requires exactly one link from the
    /// first instant the name is visible. Publishing via link and unlink
    /// would briefly expose a two-link record even in a private directory.
    pub(crate) fn create_record(
        &self,
        target: &CStr,
        bytes: &[u8],
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        self.replace_mode(target, bytes, Mode::NewRecord, validate)
    }

    /// A read-only bind for a container which may run as a different user.
    /// Only a validated cache installer, never an environment file.
    /// Container users must be able to read the generated bind mounts,
    /// even if this process inherited a private umask.
    pub(crate) fn publish_container_config(
        &self,
        target: &CStr,
        bytes: &[u8],
        new: bool,
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        self.replace_mode(target, bytes, Mode::PublicBind { new }, validate)
    }

    pub(crate) fn publish_installer(
        &self,
        target: &CStr,
        bytes: &[u8],
        new: bool,
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let name = target.to_bytes();
        if !name.starts_with(b"dependency-cache-") || !name.ends_with(b".sh") {
            return Err(invalid());
        }
        self.replace_mode(target, bytes, Mode::PublicBind { new }, validate)
    }

    /// The root is read in project containers. Never publish a key, a
    /// chain with additional material, or an arbitrary Docker copy result.
    pub(crate) fn publish_caddy_root(
        &self,
        bytes: &[u8],
        new: bool,
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        if !crate::native::https::valid_public_ca(bytes) {
            return Err(invalid());
        }
        self.replace_mode(
            c"caddy-local-authority.crt",
            bytes,
            Mode::PublicBind { new },
            validate,
        )
    }

    /// Retain Git's file mode and group. Never overwrite a late creation.
    pub(crate) fn replace_exclude(
        &self,
        bytes: &[u8],
        prior: Option<(u32, u32)>,
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let mode = match prior {
            Some((0o600 | 0o640 | 0o644, _)) => Mode::Shared(prior),
            None => Mode::NewShared,
            _ => return Err(invalid()),
        };
        self.replace_mode(c"exclude", bytes, mode, validate)
    }

    /// The address record is shared with the global stack. A new file
    /// respects the umask. An existing one keeps its mode and group.
    pub(crate) fn replace_ingress(
        &self,
        bytes: &[u8],
        prior: Option<(u32, u32)>,
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        if prior.is_some_and(|(mode, _)| !matches!(mode, 0o600 | 0o640 | 0o644)) {
            return Err(invalid());
        }
        self.replace_mode(
            c"ingress-addresses.json",
            bytes,
            Mode::Shared(prior),
            validate,
        )
    }

    /// Create a public project document without overwriting a concurrent
    /// creator. Updates preserve the previous mode and group. The caller
    /// verifies the previous inode and bytes immediately before publication.
    pub(crate) fn publish_project(
        &self,
        target: &CStr,
        bytes: &[u8],
        previous: Option<(u32, u32)>,
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let mode = match previous {
            Some((0o600 | 0o640 | 0o644, _)) => Mode::Shared(previous),
            None => Mode::NewShared,
            _ => return Err(invalid()),
        };
        self.replace_mode(target, bytes, mode, validate)
    }

    /// A killed writer must never leave a machine-local value in a
    /// sibling Git could stage. Use the same private area as the env owner.
    pub(crate) fn publish_ignored(
        &self,
        target: &CStr,
        bytes: &[u8],
        previous: Option<(u32, u32)>,
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        component(target)?;
        self.ensure_child(c".hack-staging")?;
        let stage = Directory::hold(&self.path.join(".hack-staging"), true).ok_or_else(invalid)?;
        let marker = stage.path.join(".gitignore");
        if crate::inputs::absent(&marker) {
            match stage.file(c".gitignore", libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY) {
                Ok(mut file) => {
                    file.write_all(b"*\n")?;
                    file.sync_all()?;
                }
                // A writer to a different layer may have published first.
                // Only proceed when the same private marker is readable.
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
                Err(err) => return Err(err),
            }
        }
        let bits = if target == c".gitignore" {
            previous.map_or(0o644, |(mode, _)| mode)
        } else {
            0o600
        };
        self.publish_prepared(target, bytes, bits, previous, validate)
    }

    /// Use an existing private staging directory for an output whose mode
    /// is part of the caller's journal. Never create an unrecorded guard.
    pub(crate) fn publish_prepared(
        &self,
        target: &CStr,
        bytes: &[u8],
        bits: u32,
        previous: Option<(u32, u32)>,
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        component(target)?;
        let stage = Directory::hold(&self.path.join(".hack-staging"), true).ok_or_else(invalid)?;
        let marker = stage.path.join(".gitignore");
        let check = || {
            self.check().ok_or_else(invalid)?;
            stage.check().ok_or_else(invalid)?;
            (super::private_bytes(&marker, 2).as_deref() == Some(b"*\n"))
                .then_some(())
                .ok_or_else(invalid)
        };
        check()?;
        let tmp = CString::new(format!(
            "{}.{}.tmp",
            target.to_str().map_err(|_| invalid())?,
            uuid()?
        ))?;
        let mut file = stage.file(&tmp, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY)?;
        let result = (|| {
            file.write_all(bytes)?;
            if !matches!(bits, 0o600 | 0o640 | 0o644)
                || previous.is_some_and(|(_, gid)| file.metadata().map_or(true, |m| m.gid() != gid))
            {
                return Err(invalid());
            }
            file.set_permissions(std::fs::Permissions::from_mode(bits))?;
            file.sync_all()?;
            validate()?;
            check()?;
            if previous.is_none() {
                return self.publish_from(&stage, &tmp, target, &file);
            }
            if !stage.names(&tmp, &file.metadata()?) {
                return Err(invalid());
            }
            // SAFETY: both names are single components in held directories.
            if unsafe {
                libc::renameat(
                    stage.as_raw_fd(),
                    tmp.as_ptr(),
                    self.as_raw_fd(),
                    target.as_ptr(),
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        if file.metadata().is_ok_and(|m| stage.names(&tmp, &m)) {
            stage.unlink(&tmp);
        }
        result
    }

    fn replace_mode(
        &self,
        target: &CStr,
        bytes: &[u8],
        mode: Mode,
        validate: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        component(target)?;
        self.check().ok_or_else(invalid)?;
        let temp = CString::new(format!(".{}.tmp", uuid()?)).map_err(|_| invalid())?;
        let create = if matches!(mode, Mode::Shared(None) | Mode::NewShared) {
            0o644
        } else {
            0o600
        };
        let mut file =
            self.open_file(&temp, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY, create)?;
        let result = (|| {
            match mode {
                Mode::PublicBind { .. } => {
                    file.set_permissions(std::fs::Permissions::from_mode(0o644))?
                }
                Mode::Secret { .. } | Mode::NewRecord => {
                    file.set_permissions(std::fs::Permissions::from_mode(0o600))?
                }
                Mode::Private | Mode::Shared(None) | Mode::NewShared => {}
                Mode::Shared(Some((_, group))) if file.metadata()?.gid() != group => {
                    return Err(invalid());
                }
                Mode::Shared(Some((bits, _))) => {
                    file.set_permissions(std::fs::Permissions::from_mode(bits))?;
                }
            }
            file.write_all(bytes)?;
            if matches!(
                mode,
                Mode::Secret { .. }
                    | Mode::PublicBind { .. }
                    | Mode::Shared(_)
                    | Mode::NewShared
                    | Mode::NewRecord
            ) {
                file.sync_all()?;
            }
            validate()?;
            if !self.names(&temp, &file.metadata()?) {
                return Err(invalid());
            }
            self.check().ok_or_else(invalid)?;
            if matches!(mode, Mode::NewRecord) {
                if file.metadata()?.nlink() != 1 {
                    return Err(invalid());
                }
                return self.move_exclusive(&temp, self, target);
            }
            if matches!(
                mode,
                Mode::NewShared | Mode::Secret { new: true } | Mode::PublicBind { new: true }
            ) {
                return self.publish_exclusive(&temp, target, &file);
            }
            let dir = self.as_raw_fd();
            // SAFETY: one held directory and two checked sibling names.
            if unsafe { libc::renameat(dir, temp.as_ptr(), dir, target.as_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        if (result.is_err()
            || matches!(
                mode,
                Mode::NewShared | Mode::Secret { new: true } | Mode::PublicBind { new: true }
            ))
            && file.metadata().is_ok_and(|m| self.names(&temp, &m))
        {
            self.unlink(&temp);
        }
        result
    }
}
