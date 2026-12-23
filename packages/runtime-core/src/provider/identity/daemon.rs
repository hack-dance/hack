//! Direct hackd control. A PID file is a hint, never authority to signal.
//! Prefer the kernel's bound socket names over textual matches in ps output:
//! this also discovers listeners whose pathname has since been unlinked.
use super::{ProcessIdentity, observe, verify};
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};
use std::{
    collections::BTreeSet,
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

fn refused() -> io::Error {
    io::Error::other("could not confirm ownership of the foreground daemon")
}

fn foreground(exe: &Path, args: &[Vec<u8>]) -> bool {
    let Some(name) = exe
        .file_name()
        .map(|name| name.as_bytes().to_ascii_lowercase())
    else {
        return false;
    };
    if name != b"hack" && !name.starts_with(b"hack-") {
        return false;
    }
    let mut words = args
        .iter()
        .skip(1)
        .filter(|w| !w.starts_with(b"-"))
        .map(Vec::as_slice);
    words.next() == Some(b"daemon")
        && words.next() == Some(b"start")
        && words.next().is_none()
        && args.iter().skip(1).any(|w| w == b"--foreground")
        && !args.iter().skip(1).any(|w| w == b"--")
}

#[cfg(target_os = "linux")]
fn arguments(pid: i32) -> io::Result<Vec<Vec<u8>>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(format!("/proc/{pid}/cmdline"))?
        .take(65537)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 65536 || bytes.pop() != Some(0) {
        return Err(refused());
    }
    Ok(bytes.split(|b| *b == 0).map(<[u8]>::to_vec).collect())
}

#[cfg(target_os = "macos")]
fn arguments(pid: i32) -> io::Result<Vec<Vec<u8>>> {
    super::process_arguments(pid).ok_or_else(refused)
}

fn wanted(paths: &[PathBuf], name: &[u8]) -> bool {
    paths.iter().any(|path| {
        path.is_absolute()
            && path.file_name().is_some_and(|s| {
                matches!(
                    s.as_bytes(),
                    b"hackd.sock" | b"hackd.internal.sock" | b"gateway.internal.sock"
                )
            })
            && !name.contains(&b'\n')
            && path.as_os_str().as_bytes() == name
    })
}

#[cfg(target_os = "linux")]
fn listener(row: &[u8], paths: &[PathBuf]) -> Option<PathBuf> {
    let mut rest = row;
    let mut field = || {
        let start = rest.iter().position(|b| !b.is_ascii_whitespace())?;
        rest = &rest[start..];
        let end = rest.iter().position(u8::is_ascii_whitespace)?;
        let value = &rest[..end];
        rest = &rest[end + 1..];
        Some(value)
    };
    field()?;
    field()?;
    field()?;
    // SO_ACCEPTCON, SOCK_STREAM and SS_UNCONNECTED distinguish listeners
    // from an accepted stream that still carries the local name.
    if field()? != b"00010000" || field()? != b"0001" || field()? != b"01" {
        return None;
    }
    let ino = std::str::from_utf8(field()?).ok()?.parse::<u64>().ok()?;
    wanted(paths, rest).then(|| PathBuf::from(format!("socket:[{ino}]")))
}

#[cfg(target_os = "linux")]
fn scan(paths: &[PathBuf], only: Option<i32>) -> io::Result<BTreeSet<i32>> {
    use std::{fs, os::unix::fs::MetadataExt};
    let table = fs::read("/proc/net/unix")?;
    let sockets: BTreeSet<_> = table
        .split(|b| *b == b'\n')
        .filter_map(|line| listener(line, paths))
        .collect();
    let mut found = BTreeSet::new();
    if sockets.is_empty() {
        return Ok(found);
    }
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        if pid <= 1 || only.is_some_and(|p| pid != p) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.uid() != unsafe { libc::geteuid() } {
            continue;
        }
        let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        if fds
            .flatten()
            .any(|fd| fs::read_link(fd.path()).is_ok_and(|link| sockets.contains(&link)))
        {
            found.insert(pid);
        }
    }
    if found.is_empty() && only.is_none() {
        return Err(refused());
    }
    Ok(found)
}

#[cfg(target_os = "macos")]
fn scan(paths: &[PathBuf], only: Option<i32>) -> io::Result<BTreeSet<i32>> {
    use super::super::process;
    let mut cmd = process::clean_command(Path::new("/usr/sbin/lsof"));
    cmd.args([
        "-nP",
        "-a",
        "-U",
        "-F0pn",
        "-u",
        &unsafe { libc::geteuid() }.to_string(),
    ]);
    if let Some(pid) = only {
        cmd.args(["-p", &pid.to_string()]);
    }
    let result =
        process::capture(&mut cmd, std::time::Duration::from_secs(5)).map_err(|_| refused())?;
    if !result.status.success()
        && !(result.status.code() == Some(1)
            && result.stderr.is_empty()
            && result.stdout.is_empty())
    {
        return Err(refused());
    }
    let mut found = BTreeSet::new();
    let mut current = None;
    for field in result.stdout.split(|b| *b == 0) {
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        if let Some(raw) = field.strip_prefix(b"p") {
            current = std::str::from_utf8(raw)
                .ok()
                .and_then(|s| s.parse::<i32>().ok());
        } else if let Some(name) = field.strip_prefix(b"n")
            && wanted(paths, name)
            && let Some(pid) = current
            && pid > 1
            && only.is_none_or(|p| p == pid)
        {
            found.insert(pid);
        }
    }
    Ok(found)
}

/// A held identity is local to one operation. It cannot be restored from a file.
pub struct DaemonProcess {
    identity: ProcessIdentity,
    argv: Vec<Vec<u8>>,
    paths: Vec<PathBuf>,
    #[cfg(target_os = "linux")]
    handle: OwnedFd,
    #[cfg(target_os = "linux")]
    executable: Option<std::fs::File>,
}
impl DaemonProcess {
    pub fn listeners(paths: &[PathBuf]) -> io::Result<BTreeSet<i32>> {
        scan(paths, None)
    }

    /// None means a clearly unrelated image. An uncertain identity or a
    /// foreground daemon from a different home is an error.
    pub fn capture(pid: i32, paths: &[PathBuf]) -> io::Result<Option<Self>> {
        Self::capture_inner(pid, paths, false)
    }

    /// A direct update may replace this executable while the old daemon
    /// still serves requests. Hold its open image through the last signal.
    pub fn capture_installation(pid: i32, paths: &[PathBuf]) -> io::Result<Option<Self>> {
        let held = Self::capture_inner(pid, paths, true)?;
        if let Some(owner) = &held
            && owner.identity.executable != std::env::current_exe()?
        {
            return Err(refused());
        }
        Ok(held)
    }

    /// True only for an installation capture holding an unlinked image.
    /// The procfs suffix alone cannot establish replacement.
    #[cfg(target_os = "linux")]
    pub fn holds_unlinked_image(&self) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        let Some(image) = &self.executable else {
            return Ok(false);
        };
        Ok(image.metadata()?.nlink() == 0)
    }

    fn capture_inner(pid: i32, paths: &[PathBuf], installation: bool) -> io::Result<Option<Self>> {
        if pid <= 1 || pid as u32 == std::process::id() {
            return Err(refused());
        }
        #[cfg(target_os = "linux")]
        let handle = super::linux::open_pidfd(pid)?;
        #[cfg(target_os = "linux")]
        let executable = if installation {
            use std::os::unix::fs::OpenOptionsExt;
            Some(
                std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_PATH)
                    .open(format!("/proc/{pid}/exe"))?,
            )
        } else {
            None
        };
        #[cfg(target_os = "linux")]
        let identity = match executable.as_ref() {
            Some(image) => super::linux::observe_installation_daemon(pid, image),
            None => observe(pid),
        }
        .map_err(|_| refused())?;
        #[cfg(not(target_os = "linux"))]
        let identity = {
            let _ = installation;
            observe(pid).map_err(|_| refused())?
        };
        if identity.uid != unsafe { libc::geteuid() } {
            return Err(refused());
        }
        let argv = arguments(pid)?;
        if !foreground(&identity.executable, &argv) {
            if identity.executable.file_name().is_some_and(|n| n == "bun")
                && argv.iter().any(|a| a == b"--foreground")
            {
                return Err(refused());
            }
            return Ok(None);
        }
        let held = Self {
            identity,
            argv,
            paths: paths.into(),
            #[cfg(target_os = "linux")]
            handle,
            #[cfg(target_os = "linux")]
            executable,
        };
        held.check()?;
        Ok(Some(held))
    }

    fn check(&self) -> io::Result<()> {
        let pid = self.identity.pid;
        if !scan(&self.paths, Some(pid))?.contains(&pid) || arguments(pid)? != self.argv {
            return Err(refused());
        }
        #[cfg(target_os = "linux")]
        let seen = match self.executable.as_ref() {
            Some(image) => super::linux::observe_installation_daemon(pid, image),
            None => observe(pid),
        }
        .map_err(|_| refused())?;
        #[cfg(not(target_os = "linux"))]
        let seen = observe(pid).map_err(|_| refused())?;
        verify(&self.identity, &seen, &self.identity.executable, unsafe {
            libc::geteuid()
        })
        .map_err(|_| refused())?;
        #[cfg(target_os = "linux")]
        if super::linux::process_pidfd_exited(self.handle.as_raw_fd())? {
            return Err(refused());
        }
        Ok(())
    }

    /// Recheck even on escalation. An exec retains the PID and birth time.
    pub fn request_stop(&self, force: bool) -> io::Result<()> {
        self.check()?;
        let sig = if force { libc::SIGKILL } else { libc::SIGTERM };
        #[cfg(target_os = "linux")]
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.handle.as_raw_fd(),
                sig,
                std::ptr::null::<libc::siginfo_t>(),
                0_u32,
            )
        };
        #[cfg(target_os = "macos")]
        let rc = unsafe { libc::kill(self.identity.pid, sig) };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn command_and_executable_must_both_describe_a_foreground_daemon() {
        let valid = [
            "hack",
            "--no-interactive",
            "daemon",
            "start",
            "--foreground",
        ]
        .map(|s| s.as_bytes().to_vec());
        assert!(foreground(Path::new("/a/hack-cli-compat"), &valid));
        for path in ["/usr/bin/node", "/a/hackd", "/a/bun", "/a/hacked"] {
            assert!(!foreground(Path::new(path), &valid));
        }
        let mut extra = valid.to_vec();
        extra.push(b"extra".to_vec());
        assert!(!foreground(Path::new("/a/hack"), &extra));
        assert!(!foreground(Path::new("/a/hack"), &valid[..4]));
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn exact_listener_name_and_state_are_required() {
        let paths = [PathBuf::from("/some home/daemon/hackd.sock")];
        let row =
            "0000000012: 00000002 00000000 00010000 0001 01  321 /some home/daemon/hackd.sock";
        assert_eq!(
            listener(row.as_bytes(), &paths).unwrap(),
            PathBuf::from("socket:[321]")
        );
        for other in [
            row.replace("00010000", "00000000"),
            row.replace("01  ", "03  "),
            row.replace("home", "homes"),
            format!("{row}.old"),
        ] {
            assert!(listener(other.as_bytes(), &paths).is_none());
        }
    }
}
