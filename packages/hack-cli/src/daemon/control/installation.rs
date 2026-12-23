//! The two installation repairs own only the state they observed.
//! A preview retains the original inodes. Confirmation never expands to
//! a later owner's PID, daemon or socket.
use super::{
    Api, Paths, Plan, candidate, launch,
    state::{CHANGED, State},
    status, terminate,
};
use crate::{cli::VERSION, process::interrupted_exit, saved};
use hack_runtime_core::provider::DaemonProcess;
use semver::Version;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicUsize},
    time::Duration,
};

/// Linux appends the marker to the procfs name after replacement. Only
/// remove it for display when the process image has no directory entry.
/// The displayed name cannot authorize a restart. The held daemon and
/// socket capabilities below have to independently verify the selection.
fn display_image(pid: i32) -> Option<PathBuf> {
    let path = saved::process_image(pid)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
        if let Some(name) = path.as_os_str().as_bytes().strip_suffix(b" (deleted)")
            && std::fs::metadata(format!("/proc/{pid}/exe")).is_ok_and(|m| m.nlink() == 0)
        {
            return Some(PathBuf::from(std::ffi::OsStr::from_bytes(name)));
        }
    }
    Some(path)
}

pub(crate) struct Installation {
    paths: Paths,
    pub live: bool,
    pub stale: bool,
    pub image: Option<PathBuf>,
    pub version: Option<String>,
    pub current: bool,
    pub pid: Option<i64>,
}

fn older_than_cli(version: &str) -> bool {
    match (Version::parse(version), Version::parse(VERSION)) {
        (Ok(previous), Ok(current)) => previous.cmp_precedence(&current).is_lt(),
        _ => false,
    }
}

#[cfg(target_os = "linux")]
fn matches_installation(api: &Api, pid: i32) -> bool {
    api.ok
        && api.pid == Some(pid.into())
        && (api.compatible() || api.version.as_deref().is_some_and(older_than_cli))
}

/// A manual install can replace the executable without running the updater.
/// Keep the original state and verify the peer before accepting its version.
#[cfg(target_os = "linux")]
pub(super) fn replaced_owner(
    paths: &Paths,
    state: &State,
    pid: i32,
    signal: &AtomicUsize,
) -> super::state::Checked<(DaemonProcess, Api)> {
    use crate::daemon::service::systemd::outside_unit;
    if candidate::active() || !paths.can_probe() || !outside_unit(pid) {
        return Err(CHANGED);
    }
    let owner = DaemonProcess::capture_installation(pid, &state.sockets)
        .map_err(|_| CHANGED)?
        .ok_or(CHANGED)?;
    if !owner.holds_unlinked_image().map_err(|_| CHANGED)? {
        return Err(CHANGED);
    }
    state.check(false)?;
    let api = Api::owned(paths, pid as u32, signal);
    if !matches_installation(&api, pid) || !outside_unit(pid) {
        return Err(CHANGED);
    }
    state.check(false)?;
    Ok((owner, api))
}

impl Installation {
    pub fn observe(home: &Path, signal: &AtomicUsize) -> Option<Self> {
        let paths = Paths::resolve(home)?;
        let pid = status::read_pid(&paths.root);
        let up = pid.is_some_and(status::running);
        let api = Api::probe(&paths, Duration::from_millis(500), signal);
        let image = if up && api.ok && api.pid.is_some() && api.pid == pid {
            pid.and_then(|n| i32::try_from(n).ok())
                .and_then(display_image)
        } else {
            None
        };
        let live = up || api.reachable;
        let stale = !live && (pid.is_some() || paths.socket.symlink_metadata().is_ok());
        Some(Self {
            paths,
            live,
            stale,
            image,
            current: api.ok && api.compatible(),
            version: api.version,
            pid,
        })
    }

    pub fn leftovers(&self) -> Result<Option<Cleanup>, ()> {
        if self.live {
            return Err(());
        }
        if !self.stale {
            return Ok(None);
        }
        let state = State::read(&self.paths).map_err(|_| ())?;
        if state.pid != self.pid || state.api_accepting().unwrap_or(true) {
            return Err(());
        }
        Ok(Some(Cleanup(state)))
    }

    pub fn upgrade(&self, cli: &Path) -> Option<Replacement> {
        if self.image.as_deref() != Some(cli) || candidate::active() {
            return None;
        }
        if !older_than_cli(self.version.as_deref()?) {
            return None;
        }
        let state = State::read(&self.paths).ok()?;
        let pid = i32::try_from(state.pid.filter(|_| state.pid == self.pid)?).ok()?;
        let owner = DaemonProcess::capture_installation(pid, &state.sockets).ok()??;
        state.check(false).ok()?;
        Some(Replacement { owner, pid, state })
    }
}

pub(crate) struct Cleanup(State);
impl Cleanup {
    pub fn apply(self, signal: &AtomicUsize) -> bool {
        interrupted_exit(signal).is_none()
            && self.0.check(false).is_ok()
            && self.0.cleanup_api().is_ok()
    }
}

pub(crate) struct Replacement {
    owner: DaemonProcess,
    pid: i32,
    state: State,
}
impl Replacement {
    pub fn apply(self, observed: &Installation, signal: &Arc<AtomicUsize>) -> Result<(), String> {
        let paths = &observed.paths;
        let plan = Plan::resolve(paths.root.parent().ok_or(CHANGED)?).ok_or(CHANGED)?;
        let service = plan.observe(self.state.pid, true, signal);
        if service
            .service
            .as_ref()
            .is_some_and(|job| job.requires_manager())
        {
            return Err(CHANGED.into());
        }
        let peer = Api::owned(paths, self.pid as u32, signal);
        if !(peer.ok && peer.pid == self.state.pid && peer.version == observed.version)
            || display_image(self.pid) != observed.image
        {
            return Err(CHANGED.into());
        }
        let service_path = launch::prepare(signal)?;
        self.state.check(false)?;
        terminate(paths, &self.state, &self.owner, self.pid, signal)?;
        self.state.cleanup(false)?;
        if interrupted_exit(signal).is_some() {
            return Err(CHANGED.into());
        }
        launch::detached(paths, signal, Some(&service_path))?;
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn replaced_peer_must_report_its_pid_and_an_accepted_version() {
    let mut api = Api::default();
    api.pid = Some(43);
    api.version = Some("0.1.0".into());
    assert!(!matches_installation(&api, 43));
    api.ok = true;
    assert!(!matches_installation(&api, 44));
    assert!(matches_installation(&api, 43));
    api.version = Some(VERSION.into());
    assert!(matches_installation(&api, 43));
    for version in [None, Some(""), Some("invalid"), Some("9999.0.0")] {
        api.version = version.map(str::to_owned);
        assert!(!matches_installation(&api, 43));
    }
}
