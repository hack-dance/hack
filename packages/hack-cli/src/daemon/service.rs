//! A service manager can be installed without owning the observed PID.
//! Keep this read-only. Neither a good PID nor a unit label grants control.
use crate::{
    process::{self, Task},
    settings,
};
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
    time::Duration,
};

#[cfg(any(test, target_os = "macos"))]
mod launchd;
#[cfg(target_os = "linux")]
pub(super) mod systemd;

// A direct replacement must search the same directories as the service.
#[cfg(target_os = "linux")]
pub(super) fn systemd_path(home: &Path, exe: &Path) -> Option<String> {
    let mut dirs = vec![exe.parent()?.to_owned()];
    dirs.extend(["/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    dirs.extend([".local/bin", ".bun/bin", ".hack/bin"].map(|p| home.join(p)));
    std::env::join_paths(dirs).ok()?.into_string().ok()
}

#[cfg(any(test, target_os = "macos"))]
pub(super) fn launchd_path(home: &Path) -> Option<String> {
    let mut dirs = ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin", "/bin"]
        .map(PathBuf::from)
        .to_vec();
    dirs.extend([".bun/bin", ".hack/bin"].map(|p| home.join(p)));
    std::env::join_paths(dirs).ok()?.into_string().ok()
}

#[derive(Serialize)]
pub(super) struct Service {
    pub manager: &'static str,
    available: bool,
    installed: bool,
    enabled: Option<bool>,
    active: bool,
    pid: Option<i64>,
    pub owns_daemon: bool,
    summary: String,
    next_step: Option<&'static str>,
    #[serde(skip)]
    warn: bool,
}

#[derive(Serialize)]
pub(super) struct Launchd {
    installed: bool,
    pub loaded: bool,
    running: bool,
    pid: Option<i64>,
    pub exit_status: Option<i64>,
    plist_path: PathBuf,
}

#[derive(Default)]
pub(super) struct Observation {
    pub service: Option<Service>,
    pub launchd: Option<Launchd>,
    pub requires_install: bool,
}

impl Service {
    pub(super) fn requires_manager(&self) -> bool {
        self.installed || self.active || self.owns_daemon
    }
}
impl Observation {
    pub fn log(&self, status: &str) -> std::io::Result<()> {
        let Some(service) = &self.service else {
            return Ok(());
        };
        if let Some(agent) = &self.launchd {
            if !agent.installed || status == "starting" {
                return Ok(());
            }
            let state = if !agent.loaded {
                "not loaded"
            } else if matches!(status, "running" | "incompatible") {
                "loaded"
            } else {
                "loaded (not running)"
            };
            crate::output::text(&format!("  launchd: {state}"))?;
        } else {
            let owner = if service.owns_daemon {
                " (manages this hackd)"
            } else {
                ""
            };
            let fix = service
                .next_step
                .map(|cmd| format!(" | Run: {cmd}"))
                .unwrap_or_default();
            let message = format!("  systemd: {}{owner}{fix}", service.summary);
            if service.warn {
                crate::output::diagnostic(&format!("WARN: {message}"));
            } else {
                crate::output::text(&message)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Plan {
    pub(super) path: PathBuf,
    pub(super) allowed: bool,
}

impl Plan {
    pub(super) fn denial(&self) -> Option<(&'static str, String)> {
        if self.allowed {
            return None;
        }
        let (manager, key, job) = if cfg!(target_os = "macos") {
            ("launchd", "LAUNCHD", "launchd")
        } else {
            ("systemd", "SYSTEMD", "user")
        };
        if settings::var(&format!("HACK_{key}_DISABLE"))?.trim() == "1" {
            Some((
                "disabled",
                format!("{manager} management is disabled by HACK_{key}_DISABLE=1."),
            ))
        } else {
            Some((
                "isolated-hack-home",
                format!(
                    "{manager} management is disabled for an isolated HACK_HOME: the hackd {job} service belongs to $HOME/.hack. Set HACK_{key}_ALLOW_ISOLATED_HOME=1 to manage it anyway."
                ),
            ))
        }
    }

    pub fn resolve(home: &Path) -> Option<Self> {
        let user = settings::absolute(Path::new(&settings::var("HOME")?))?;
        let isolated = home != user.join(".hack");
        #[cfg(target_os = "macos")]
        let (name, path) = (
            "LAUNCHD",
            user.join("Library/LaunchAgents/dance.hack.hackd.plist"),
        );
        #[cfg(target_os = "linux")]
        let (name, path) = {
            let xdg = PathBuf::from(settings::var("XDG_CONFIG_HOME")?);
            let config = if xdg.is_absolute() {
                settings::absolute(&xdg)?
            } else {
                user.join(".config")
            };
            ("SYSTEMD", config.join("systemd/user/hackd.service"))
        };
        let allowed = settings::var(&format!("HACK_{name}_DISABLE"))?.trim() != "1"
            && (!isolated
                || settings::var(&format!("HACK_{name}_ALLOW_ISOLATED_HOME"))?.trim() == "1");
        Some(Self { path, allowed })
    }
}

pub(super) fn read(
    program: impl AsRef<std::ffi::OsStr>,
    args: &[&str],
    signal: &AtomicUsize,
) -> (i32, String, String) {
    match Task::capture(
        process::tool(program).args(args),
        &[],
        signal,
        Duration::from_secs(10),
    ) {
        Ok(r) => (
            r.status.code().unwrap_or(1),
            String::from_utf8_lossy(&r.stdout).into_owned(),
            String::from_utf8_lossy(&r.stderr).into_owned(),
        ),
        Err(e) => (
            match e.kind() {
                std::io::ErrorKind::NotFound => 127,
                std::io::ErrorKind::TimedOut => 124,
                // The Linux service runner treats an invalid executable
                // as unavailable. A tool refused by policy still gets 126.
                #[cfg(target_os = "linux")]
                _ if e.raw_os_error() == Some(libc::ENOEXEC) => 127,
                _ => 126,
            },
            String::new(),
            String::new(),
        ),
    }
}

pub(crate) struct ServiceAudit {
    pub manager: Option<&'static str>,
    pub running: bool,
    pub installed: bool,
    pub managed: bool,
    pub summary: String,
    pub warn: bool,
    pub next: Option<&'static str>,
}

pub(crate) fn audit(signal: &AtomicUsize) -> Option<ServiceAudit> {
    let home = settings::absolute(
        &settings::activated_cli_home()
            .ok()?
            .or_else(settings::home)?,
    )?;
    let paths = super::paths::Paths::resolve(&home)?;
    let plan = Plan::resolve(&home)?;
    let pid = super::status::read_pid(&paths.root);
    let running = pid.is_some_and(super::status::running);
    let Some(seen) = plan.observe(pid, running, signal).service else {
        return Some(ServiceAudit {
            manager: None,
            running,
            installed: false,
            managed: false,
            summary: if running {
                "running, started directly"
            } else {
                "not running"
            }
            .into(),
            warn: false,
            next: None,
        });
    };
    Some(ServiceAudit {
        manager: Some(seen.manager),
        running,
        installed: seen.installed,
        managed: seen.owns_daemon,
        summary: seen.summary,
        warn: seen.warn,
        next: seen.next_step,
    })
}
