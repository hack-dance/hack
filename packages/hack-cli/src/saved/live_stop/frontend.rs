//! Advisory only. Lost means we observed the same live owner with a
//! different parent. An absent process, a new boot, an unreadable row or
//! uncertain observations never grant authority for a signal or a cleanup.
use super::Original;
use crate::process::Task;
use std::{
    process::Command,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

pub struct Frontend {
    pid: u64,
    uid: u64,
    parent: u64,
    birth: String,
    boot: String,
}

impl From<Original> for Frontend {
    fn from(original: Original) -> Self {
        Self {
            pid: original.pid,
            uid: original.uid,
            parent: original.parent,
            birth: original.birth,
            boot: original.boot,
        }
    }
}

impl Frontend {
    /// A healthy owner can be ruled out in one kernel read. This shortcut
    /// can only suppress a warning. To emit one we need two stable birth
    /// observations in the same time zone and locale as the original CLI.
    #[cfg(target_os = "macos")]
    fn maybe_reparented(&self) -> bool {
        let Ok(pid) = i32::try_from(self.pid) else {
            return false;
        };
        let mut data = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let size = std::mem::size_of::<libc::proc_bsdinfo>();
        // SAFETY: libproc receives writable storage of exactly this type
        // and byte count. No pointer is retained after the call.
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                data.as_mut_ptr().cast(),
                size as i32,
            )
        };
        if read as usize != size {
            return false;
        }
        // SAFETY: proc_pidinfo returned the complete record above.
        let row = unsafe { data.assume_init() };
        u64::from(row.pbi_pid) == self.pid
            && u64::from(row.pbi_uid) == self.uid
            && row.pbi_status != libc::SZOMB
            && u64::from(row.pbi_ppid) != self.parent
    }

    fn parent_of_same_owner(&self, bytes: &[u8]) -> Option<u64> {
        let text = std::str::from_utf8(bytes).ok()?.strip_suffix('\n')?;
        if text.contains(['\r', '\n']) {
            return None;
        }
        let mut row = text.split_ascii_whitespace();
        let pid = row.next()?.parse::<u64>().ok()?;
        let parent = row.next()?.parse::<u64>().ok()?;
        let uid = row.next()?.parse::<u64>().ok()?;
        let state = row.next()?;
        let mut birth = self.birth.split(' ');
        (pid == self.pid
            && uid == self.uid
            && matches!(
                state.as_bytes().first()?,
                b'D' | b'I' | b'R' | b'S' | b'T' | b't' | b'U' | b'W'
            )
            && row.all(|part| birth.next() == Some(part))
            && birth.next().is_none())
        .then_some(parent)
    }

    fn confirm(&self, session: &[u8], before: &[u8], after: &[u8]) -> bool {
        let Some(session) = session.strip_suffix(b"\n") else {
            return false;
        };
        session.eq_ignore_ascii_case(self.boot.as_bytes())
            && self.parent_of_same_owner(before).is_some_and(|parent| {
                parent != self.parent && self.parent_of_same_owner(after) == Some(parent)
            })
    }

    pub fn lost(&self, signal: &AtomicUsize) -> bool {
        #[cfg(target_os = "macos")]
        if !self.maybe_reparented() {
            return false;
        }
        let end = Instant::now() + Duration::from_secs(15);
        let read = |bin: &str, args: &[&str]| {
            let mut cmd = Command::new(bin);
            cmd.env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("LC_ALL", "C")
                .args(args);
            Task::inspect(
                &mut cmd,
                signal,
                end.checked_duration_since(Instant::now())?,
            )
        };
        let confirm = || {
            let session = read("/usr/sbin/sysctl", &["-n", "kern.bootsessionuuid"])?;
            let pid = self.pid.to_string();
            // Inspect only the selected process. No command, argument or
            // environment bytes from it are requested or displayed.
            let row = || {
                read(
                    "/bin/ps",
                    &["-ww", "-p", &pid, "-o", "pid=,ppid=,uid=,state=,lstart="],
                )
            };
            Some(self.confirm(&session, &row()?, &row()?))
        };
        confirm().unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> Frontend {
        Frontend {
            pid: 17,
            uid: 501,
            parent: 11,
            boot: "3dc37d60-9c4c-4660-a185-b385595a8266".into(),
            birth: "Thu Apr 9 09:55:11 2026".into(),
        }
    }

    #[test]
    fn only_a_stable_reparented_owner_gets_a_lost_notice() {
        let saved = owner();
        let boot = format!("{}\n", saved.boot.to_uppercase());
        let session = boot.as_bytes();
        let lost = "   17    1  501 S+  Thu Apr  9 09:55:11 2026\n";
        let row = lost.as_bytes();
        assert!(saved.confirm(session, row, row));
        assert!(!saved.confirm(b"previous\n", row, row));
        for other in [
            lost.replace("17 ", "19 "),
            lost.replace("501", "502"),
            lost.replace(" 1 ", " 11 "),
            lost.replace(" 1 ", " 12 "),
            lost.replace("S+", "Z"),
            lost.replace("S+", "?"),
            lost.replace("11 2026", "10 2026"),
            lost.trim().to_owned(),
            lost.repeat(2),
        ] {
            assert!(!saved.confirm(session, row, other.as_bytes()));
            assert!(!saved.confirm(session, other.as_bytes(), row));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_identifies_our_own_parent_and_refuses_a_different_birth() {
        let mut saved = owner();
        saved.pid = u64::from(std::process::id());
        // SAFETY: both calls are read-only and take no arguments.
        saved.uid = u64::from(unsafe { libc::geteuid() });
        saved.parent = unsafe { libc::getppid() } as u64;
        assert!(!saved.maybe_reparented());
        saved.parent += 1;
        assert!(saved.maybe_reparented());
        let read = |bin: &str, args: &[&str]| {
            let result = Command::new(bin)
                .args(args)
                .env_clear()
                .env("LC_ALL", "C")
                .output()
                .unwrap();
            assert!(result.status.success());
            String::from_utf8(result.stdout)
                .unwrap()
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        saved.boot = read("/usr/sbin/sysctl", &["-n", "kern.bootsessionuuid"]).to_lowercase();
        saved.birth = read("/bin/ps", &["-p", &saved.pid.to_string(), "-o", "lstart="]);
        let signal = AtomicUsize::new(0);
        assert!(saved.lost(&signal));
        saved.birth.push('0');
        assert!(!saved.lost(&signal));
    }
}
