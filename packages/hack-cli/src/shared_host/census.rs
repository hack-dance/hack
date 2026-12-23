//! Match the UTC process birth used by the shared-host claim. Observe
//! numeric identities only. Never inspect process arguments or environments.
use super::{Failure, Result};
use crate::{host::processes::system_ps, process::Task};
use std::{
    collections::BTreeMap,
    process::Command,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Identity {
    pub pid: i32,
    pub birth: String,
}
#[derive(Clone)]
struct Row {
    parent: i32,
    group: i32,
    uid: i64,
    birth: String,
}
struct Census(BTreeMap<i32, Row>);

const ERROR: Failure = Failure::Census;

impl Census {
    fn read(signal: &AtomicUsize) -> Result<Self> {
        let mut command = Command::new(system_ps().ok_or(ERROR)?);
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .env("TZ", "UTC0")
            .args(["-A", "-o", "pid=,ppid=,pgid=,uid=,stat=,lstart="]);
        let raw = Task::inspect(&mut command, signal, Duration::from_secs(2)).ok_or(ERROR)?;
        Self::parse(std::str::from_utf8(&raw).map_err(|_| ERROR)?)
    }
    fn parse(raw: &str) -> Result<Self> {
        let mut all = BTreeMap::new();
        for line in raw.lines().filter(|s| !s.trim().is_empty()) {
            let mut fields = line.split_ascii_whitespace();
            let pid = fields.next().and_then(|s| s.parse().ok()).ok_or(ERROR)?;
            let parent = fields.next().and_then(|s| s.parse().ok()).ok_or(ERROR)?;
            let group = fields.next().and_then(|s| s.parse().ok()).ok_or(ERROR)?;
            let uid = fields
                .next()
                .and_then(|s| s.parse::<i64>().ok())
                .filter(|uid| (i64::from(i32::MIN)..=i64::from(u32::MAX)).contains(uid))
                .ok_or(ERROR)?;
            if fields.next().ok_or(ERROR)?.starts_with('Z') {
                continue;
            }
            let birth = fields.collect::<Vec<_>>().join(" ");
            if birth.is_empty()
                || birth.len() > 64
                || all
                    .insert(
                        pid,
                        Row {
                            parent,
                            group,
                            uid,
                            birth,
                        },
                    )
                    .is_some()
            {
                return Err(ERROR);
            }
        }
        if !all.contains_key(&(std::process::id() as i32)) {
            return Err(ERROR);
        }
        Ok(Self(all))
    }
    fn matches(&self, id: &Identity) -> bool {
        self.0.get(&id.pid).is_some_and(|row| row.birth == id.birth)
    }
    fn authorized(&self, id: &Identity, leader: i32) -> bool {
        id.pid > 1
            && leader > 1
            && self.matches(id)
            && self.0.get(&id.pid).is_some_and(|row| {
                row.group == leader && row.uid == i64::from(unsafe { libc::getuid() })
            })
            && self
                .0
                .get(&(std::process::id() as i32))
                .is_some_and(|row| row.group != leader)
    }
    fn tree(&self, leader: &Identity) -> Result<Vec<Identity>> {
        let mut ids = vec![leader.clone()];
        let mut index = 0;
        while index < ids.len() {
            let parent = &ids[index];
            if !self.authorized(parent, leader.pid) {
                return Err(Failure::Claim);
            }
            let pid = parent.pid;
            for (child, row) in &self.0 {
                if row.parent == pid {
                    if ids.len() >= self.0.len() {
                        return Err(ERROR);
                    }
                    ids.push(Identity {
                        pid: *child,
                        birth: row.birth.clone(),
                    });
                }
            }
            index += 1;
        }
        ids.reverse();
        Ok(ids)
    }
}

pub(super) fn identify(pid: i32, signal: &AtomicUsize) -> Result<Identity> {
    let census = Census::read(signal)?;
    let id = Identity {
        pid,
        birth: census.0.get(&pid).ok_or(Failure::Spawn)?.birth.clone(),
    };
    if !census.authorized(&id, pid) {
        return Err(Failure::Claim);
    }
    Ok(id)
}

impl Identity {
    pub fn live(&self, signal: &AtomicUsize) -> Result<bool> {
        let census = Census::read(signal)?;
        if !census.matches(self) {
            return Ok(false);
        }
        if !census.authorized(self, self.pid) {
            return Err(Failure::Claim);
        }
        Ok(true)
    }

    pub fn stop(&self, grace: Duration, verify: &dyn Fn() -> Result<()>) -> Result<Stopped> {
        let signal = AtomicUsize::new(0);
        let census = Census::read(&signal)?;
        if !census.matches(self) {
            return Ok(Stopped::Absent);
        }
        let mut pending = census.tree(self)?;
        for (sig, wait) in [
            (libc::SIGTERM, grace),
            (libc::SIGKILL, Duration::from_secs(1)),
        ] {
            for id in &pending {
                id.send(self.pid, sig, &signal, verify)?;
            }
            let until = Instant::now() + wait;
            loop {
                let census = Census::read(&signal)?;
                pending.retain(|id| census.matches(id));
                if pending.is_empty() {
                    return Ok(Stopped::Confirmed);
                }
                if Instant::now() >= until {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Ok(Stopped::Unconfirmed)
    }

    fn send(
        &self,
        leader: i32,
        sig: i32,
        signal: &AtomicUsize,
        verify: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        #[cfg(target_os = "linux")]
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        #[cfg(target_os = "linux")]
        let fd = {
            // SAFETY: open a process descriptor for one positive PID. Keep
            // it pinned from before the final census through delivery.
            let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, self.pid, 0) } as i32;
            if raw < 0 {
                return if std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                    Ok(())
                } else {
                    Err(ERROR)
                };
            }
            unsafe { OwnedFd::from_raw_fd(raw) }
        };
        let census = Census::read(signal)?;
        if !census.matches(self) {
            return Ok(());
        }
        if !census.authorized(self, leader) {
            return Err(Failure::Claim);
        }
        verify()?;
        // SAFETY: only signal an observed member of this detached tree.
        // macOS lacks pidfds, so its PID and birth checks are best effort.
        #[cfg(target_os = "linux")]
        let sent = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                fd.as_raw_fd(),
                sig,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        #[cfg(not(target_os = "linux"))]
        let sent = unsafe { libc::kill(self.pid, sig) };
        if sent < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
            return Err(ERROR);
        }
        Ok(())
    }
}

pub(super) enum Stopped {
    Confirmed,
    Absent,
    Unconfirmed,
}

// Darwin ps shows the uid of nobody as -2. A detached helper may
// coexist with those processes, but we must never signal them.
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signed_system_uid_preserves_the_census_without_authorizing_its_owner() {
        let me = std::process::id() as i32;
        let pid = me + 1;
        let birth = "Sat Jan 1 12:00:00 2022";
        let raw = format!("{me} 1 {me} 501 S {birth}\n{pid} 1 {pid} -2 S {birth}\n");
        let census = Census::parse(&raw).unwrap();
        let other = Identity {
            pid,
            birth: birth.to_owned(),
        };
        assert!(census.matches(&other));
        assert!(!census.authorized(&other, pid));
        assert!(Census::parse(&raw.replace("-2", "unknown")).is_err());
        assert!(Census::parse(&raw.replace("-2", "4294967296")).is_err());
    }
}
