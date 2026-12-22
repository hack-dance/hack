//! Use the same controlled UTC process snapshot as the command supervisor.
//! A missing process and a failed observation have different meanings.
use super::{
    Journal,
    format::{Event, millis},
    inspect::{Identity, Owner},
};
use crate::{host::processes::Snapshot, inputs};
use serde::Serialize;
use std::{io, sync::atomic::AtomicUsize};

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Child {
    Alive,
    Gone,
    Unknown,
}

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Ownership {
    Ended,
    Starting,
    Alive,
    Indeterminate,
    OwnerLost { reason: &'static str, child: Child },
}

impl Identity {
    pub fn observed(&self, table: &Snapshot) -> Option<bool> {
        if table.unavailable(self.pid) {
            return None;
        }
        Some(
            table
                .get(self.pid)
                .is_some_and(|row| row.birth == self.birth),
        )
    }
}
pub(super) fn snapshot(
    owner: Option<&Owner>,
    child: Option<&Identity>,
    signal: &AtomicUsize,
) -> Option<Snapshot> {
    let pids: Vec<_> = owner
        .map(|o| o.identity.pid)
        .into_iter()
        .chain(child.map(|c| c.pid))
        .collect();
    Snapshot::commands(Some(&pids), signal)
}

#[cfg(target_os = "linux")]
fn boot() -> Option<i64> {
    std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|s| s.strip_prefix("btime "))?
        .parse::<i64>()
        .ok()?
        .checked_mul(1000)
}
#[cfg(target_os = "macos")]
fn boot() -> Option<i64> {
    let mut value = std::mem::MaybeUninit::<libc::timeval>::uninit();
    let mut len = std::mem::size_of::<libc::timeval>();
    // SAFETY: kern.boottime returns a timeval. Validate the returned size
    // before accessing the output. No new value is supplied.
    if unsafe {
        libc::sysctlbyname(
            c"kern.boottime".as_ptr(),
            value.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || len != std::mem::size_of::<libc::timeval>()
    {
        return None;
    }
    // SAFETY: sysctl filled a complete timeval.
    unsafe { value.assume_init() }.tv_sec.checked_mul(1000)
}

impl Journal {
    pub(super) fn child_state(&self, child: Option<&Identity>, table: &Snapshot) -> Child {
        if let Some(child) = child {
            match child.birth.as_str() {
                "exited-before-observation" => return Child::Gone,
                "unobserved" => {}
                _ => {
                    return match child.observed(table) {
                        Some(true) => Child::Alive,
                        Some(false) => Child::Gone,
                        None => Child::Unknown,
                    };
                }
            }
        } else if inputs::absent(&self.path.join("spawning.json")) {
            return Child::Gone;
        }
        let accepted = millis(&self.meta.accepted_at).unwrap_or(i64::MAX);
        if boot().is_some_and(|time| time > accepted.saturating_add(60000)) {
            Child::Gone
        } else {
            Child::Unknown
        }
    }

    pub(super) fn ownership(
        &self,
        events: &[Event],
        now: i64,
        signal: &AtomicUsize,
    ) -> io::Result<Ownership> {
        if events.iter().any(Event::ended) {
            return Ok(Ownership::Ended);
        }
        let Some(owner) = self.owner().ok_or(io::ErrorKind::PermissionDenied)? else {
            return Ok(
                if now.saturating_sub(
                    millis(&self.meta.accepted_at).ok_or(io::ErrorKind::InvalidData)?,
                ) < 30000
                {
                    Ownership::Starting
                } else {
                    let child = self.child().ok_or(io::ErrorKind::PermissionDenied)?;
                    let Some(table) = snapshot(None, child.as_ref(), signal) else {
                        return Ok(Ownership::Indeterminate);
                    };
                    Ownership::OwnerLost {
                        reason: "supervisor_never_started",
                        child: self.child_state(child.as_ref(), &table),
                    }
                },
            );
        };
        let child = self.child().ok_or(io::ErrorKind::PermissionDenied)?;
        let Some(table) = snapshot(Some(&owner), child.as_ref(), signal) else {
            return Ok(Ownership::Indeterminate);
        };
        Ok(match owner.identity.observed(&table) {
            None => Ownership::Indeterminate,
            Some(true) => Ownership::Alive,
            Some(false) => Ownership::OwnerLost {
                reason: "supervisor_lost",
                child: self.child_state(child.as_ref(), &table),
            },
        })
    }
}
