//! Cancellation never grants authority from a numeric PID or process group
//! alone. A lost owner may leave descendants. Remember only identities seen
//! between matching observations of the group's original leader.
use super::{
    Journal,
    identity::{Child, snapshot},
    inspect::{Identity, Owner},
};
use crate::{host::processes::Snapshot, inputs, process::interrupted_exit};
use std::{
    collections::BTreeMap,
    io,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const GRACE: Duration = Duration::from_secs(2);

pub(super) fn pause(signal: &AtomicUsize) -> io::Result<()> {
    if interrupted_exit(signal).is_some() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    std::thread::sleep(Duration::from_millis(100));
    Ok(())
}

impl Identity {
    fn member(&self, table: &Snapshot) -> bool {
        self.observed(table) == Some(true)
            && table
                .get(self.pid)
                .is_some_and(|row| row.group == self.process_group_id)
    }

    fn leader(&self, table: &Snapshot) -> bool {
        self.pid == self.process_group_id && self.member(table)
    }

    fn send(&self, signal: &AtomicUsize, group: bool, action: i32) -> bool {
        let Ok(pid) = i32::try_from(self.pid) else {
            return false;
        };
        // SAFETY: getpgrp has no arguments and never changes state.
        let own = unsafe { libc::getpgrp() };
        if pid <= 1 || self.pid == std::process::id() || self.process_group_id == own as u32 {
            return false;
        }
        let Some(table) = snapshot(None, Some(self), signal) else {
            return false;
        };
        if !self.member(&table)
            || group && !self.leader(&table)
            || interrupted_exit(signal).is_some()
        {
            return false;
        }
        // SAFETY: positive pid and verified current group. Negative targets
        // can only be the original leader's own process group, never -1.
        unsafe {
            libc::getpgid(pid) == self.process_group_id as i32
                && libc::kill(if group { -pid } else { pid }, action) == 0
        }
    }
}

pub(super) struct Attempt {
    pub owner: Option<Owner>,
    pub child: Option<Identity>,
    pub supervisor: bool,
    pub group: bool,
    pub descendants: &'static str,
    pub refused: Vec<&'static str>,
}

impl Journal {
    pub(super) fn stopping(&self, owner: Option<&Owner>, signal: &AtomicUsize) -> bool {
        !inputs::absent(&self.path.join("stopping"))
            && owner.is_some_and(|o| {
                snapshot(Some(o), None, signal).is_some_and(|table| o.identity.member(&table))
            })
    }

    pub(super) fn request_stop(
        &self,
        owner: Option<&Owner>,
        child: Option<&Identity>,
        signal: &AtomicUsize,
    ) -> io::Result<Attempt> {
        let mut attempt = Attempt {
            owner: owner.cloned(),
            child: child.cloned(),
            supervisor: false,
            group: false,
            descendants: "not_applicable",
            refused: vec![],
        };
        let Some(table) = snapshot(owner, child, signal) else {
            return Ok(attempt);
        };
        self.current()?;
        if let Some(owner) = owner {
            if owner.identity.member(&table) && self.owner().flatten().as_ref() == Some(owner) {
                attempt.supervisor = owner.identity.send(signal, false, libc::SIGTERM);
            } else if table.get(owner.identity.pid).is_some() {
                attempt.refused.push("supervisor");
            }
        }
        if let Some(child) = child {
            if child.leader(&table) && self.child().flatten().as_ref() == Some(child) {
                if !attempt.supervisor
                    && owner.is_none_or(|o| o.identity.observed(&table) == Some(false))
                {
                    let (sent, descendants) = self.orphan(&attempt, child, signal)?;
                    attempt.group = sent;
                    attempt.descendants = descendants;
                }
            } else if table.get(child.pid).is_some() {
                attempt.refused.push("child");
            }
        }
        Ok(attempt)
    }

    pub(super) fn still_owned(&self, attempt: &Attempt) -> bool {
        self.current().is_ok()
            && self.owner().as_ref() == Some(&attempt.owner)
            && self.child().as_ref() == Some(&attempt.child)
    }

    fn orphan(
        &self,
        attempt: &Attempt,
        child: &Identity,
        signal: &AtomicUsize,
    ) -> io::Result<(bool, &'static str)> {
        let mut tracked = Members::new(child);
        tracked.observe(child, signal);
        if !self.still_owned(attempt) {
            return Ok((false, "not_confirmed"));
        }
        let sent = child.send(signal, true, libc::SIGTERM);
        let begin = Instant::now();
        while begin.elapsed() < GRACE {
            pause(signal)?;
            tracked.observe(child, signal);
            if tracked.remaining(signal).is_some_and(|v| v.is_empty()) {
                return Ok((sent, tracked.verdict()));
            }
        }
        tracked.observe(child, signal);
        if !self.still_owned(attempt) {
            return Ok((sent, "not_confirmed"));
        }
        child.send(signal, true, libc::SIGKILL);
        for member in tracked.remaining(signal).unwrap_or_default() {
            member.send(signal, false, libc::SIGKILL);
        }
        let begin = Instant::now();
        loop {
            if tracked.remaining(signal).is_some_and(|v| v.is_empty()) {
                return Ok((sent, tracked.verdict()));
            }
            if begin.elapsed() >= GRACE {
                return Ok((sent, "not_confirmed"));
            }
            pause(signal)?;
        }
    }

    pub(super) fn force_stop(&self, attempt: &Attempt, signal: &AtomicUsize) -> io::Result<bool> {
        let owner = attempt.owner.as_ref();
        let child = attempt.child.as_ref();
        let Some(table) = snapshot(owner, child, signal) else {
            return Ok(false);
        };
        if !self.still_owned(attempt) {
            return Ok(false);
        }
        if attempt.supervisor
            && let Some(owner) = owner
            && owner.identity.member(&table)
        {
            owner.identity.send(signal, false, libc::SIGKILL);
        }
        if let Some(child) = child
            && attempt.supervisor
            && self.still_owned(attempt)
            && attempt.descendants == "not_applicable"
            && child.leader(&table)
        {
            child.send(signal, true, libc::SIGKILL);
        }
        let begin = Instant::now();
        loop {
            if let Some(rows) = snapshot(owner, child, signal)
                && owner.is_none_or(|o| o.identity.observed(&rows) == Some(false))
                && (child.is_none_or(|c| c.observed(&rows) == Some(false))
                    || begin.elapsed() >= GRACE)
            {
                return Ok(self.still_owned(attempt));
            }
            if begin.elapsed() >= GRACE {
                return Ok(false);
            }
            pause(signal)?
        }
    }

    pub(super) fn stop_overdue(&self, signal: &AtomicUsize) -> io::Result<bool> {
        let owner = self.owner().ok_or(io::ErrorKind::InvalidData)?;
        let Some(child) = self.child().flatten() else {
            return Ok(false);
        };
        let Some(table) = snapshot(owner.as_ref(), Some(&child), signal) else {
            return Ok(false);
        };
        self.current()?;
        if owner
            .as_ref()
            .is_none_or(|v| v.identity.observed(&table) != Some(false))
            || !child.leader(&table)
            || self.child().flatten().as_ref() != Some(&child)
            || self.owner() != Some(owner)
        {
            return Ok(false);
        }
        child.send(signal, true, libc::SIGKILL);
        let begin = Instant::now();
        while begin.elapsed() < GRACE {
            if self.child().flatten().as_ref() != Some(&child) {
                return Ok(false);
            }
            if self.child_gone(signal) {
                return Ok(true);
            }
            pause(signal)?;
        }
        Ok(false)
    }

    pub(super) fn child_gone(&self, signal: &AtomicUsize) -> bool {
        let Some(child) = self.child() else {
            return false;
        };
        snapshot(None, child.as_ref(), signal)
            .is_some_and(|table| self.child_state(child.as_ref(), &table) == Child::Gone)
    }
}

struct Members {
    tracked: BTreeMap<u32, Identity>,
    verified: bool,
    complete: bool,
}
impl Members {
    fn new(child: &Identity) -> Self {
        Self {
            tracked: BTreeMap::from([(child.pid, child.clone())]),
            verified: false,
            complete: true,
        }
    }
    fn observe(&mut self, child: &Identity, signal: &AtomicUsize) {
        let owns = || snapshot(None, Some(child), signal).is_some_and(|table| child.leader(&table));
        if !owns() {
            return;
        }
        let Some(table) = Snapshot::commands(None, signal) else {
            self.complete = false;
            return;
        };
        if !child.leader(&table) || !owns() {
            return;
        }
        self.verified = true;
        for pid in table.group(child.process_group_id) {
            if let Some(row) = table.get(pid) {
                self.tracked.entry(pid).or_insert_with(|| Identity {
                    pid,
                    birth: row.birth.clone(),
                    process_group_id: row.group,
                });
            }
        }
    }
    fn remaining(&self, signal: &AtomicUsize) -> Option<Vec<&Identity>> {
        let pids: Vec<_> = self.tracked.keys().copied().collect();
        let rows = Snapshot::commands(Some(&pids), signal)?;
        Some(
            self.tracked
                .values()
                .filter(|member| member.observed(&rows) != Some(false))
                .collect(),
        )
    }
    fn verdict(&self) -> &'static str {
        if self.complete && self.verified {
            "stopped"
        } else {
            "not_confirmed"
        }
    }
}
