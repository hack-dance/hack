//! Retain the original PID descriptor across the unit write and enable.
//! Do not select a new process from a pidfile after that boundary.
use super::super::{Api, Paths, state::State, status, terminate};
use crate::daemon::service::systemd::in_unit;
use hack_runtime_core::provider::DaemonProcess;
use std::sync::atomic::AtomicUsize;
pub(super) struct Direct {
    pid: i32,
    state: State,
    owner: DaemonProcess,
}
impl Direct {
    pub fn capture(paths: &Paths, signal: &AtomicUsize) -> Option<Option<Self>> {
        let state = State::read(paths).ok()?;
        let Some(pid) = state.pid else {
            return Some(None);
        };
        if !status::running(pid) || in_unit(pid) {
            return None;
        }
        let pid = pid.try_into().ok()?;
        let owner = DaemonProcess::capture(pid, &state.sockets).ok()??;
        let direct = Self { pid, state, owner };
        direct.check(paths, signal)?;
        Some(Some(direct))
    }
    pub fn check(&self, paths: &Paths, signal: &AtomicUsize) -> Option<()> {
        self.state.check(false).ok()?;
        if in_unit(self.pid.into())
            || !paths.can_probe()
            || !Api::owned(paths, self.pid as u32, signal).compatible()
            || !self.state.listeners().ok()?.contains(&self.pid)
        {
            return None;
        }
        self.state.check(false).ok()
    }
    pub fn stop(self, paths: &Paths, signal: &AtomicUsize) -> Option<()> {
        self.check(paths, signal)?;
        terminate(paths, &self.state, &self.owner, self.pid, signal).ok()?;
        self.state.cleanup(false).ok()?;
        Some(())
    }
}
