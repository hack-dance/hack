use super::*;
use crate::{daemon::paths, host::Program};
use std::{fs, os::unix::fs::MetadataExt};
const INSTALL: &str = "hack daemon install";
const RESTART: &str = "hack daemon restart";
const TEMPLATE: &str = include_str!("../../../hackd.service.in");

/// Status and control must run the exact tool they checked, even when
/// its path is not Unicode. Only diagnostics use a printable spelling.
pub(in crate::daemon) fn query(
    program: &str,
    args: &[&str],
    signal: &AtomicUsize,
) -> (i32, String, String) {
    let Some(path) = Program::on_path(program) else {
        return (127, String::new(), format!("{program} not found"));
    };
    if let Err(reason) = paths::trusted(&path) {
        return (
            126,
            String::new(),
            format!("refusing to run {}: {reason}", path.display()),
        );
    }
    read(&path, args, signal)
}

// Parse only the absolute program spelling used by the supported unit.
// Never pass an ExecStart expression to the shell.
fn program(text: &str) -> Result<Option<String>, ()> {
    let mut lines = text.lines().filter_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name.trim() == "ExecStart").then_some(value.trim())
    });
    let Some(value) = lines.next() else {
        return Ok(None);
    };
    if lines.next().is_some() {
        return Err(());
    }
    if value.is_empty() {
        return Ok(None);
    }
    if value.ends_with('\\') {
        return Err(());
    }
    let word = if let Some(quoted) = value.strip_prefix('"') {
        quoted.split_once('"').ok_or(())?.0
    } else {
        value.split_whitespace().next().ok_or(())?
    };
    if !word.starts_with('/')
        || word.contains(['\\', '$', '\''])
        || word.replace("%%", "").contains('%')
    {
        return Err(());
    }
    Ok(Some(word.replace("%%", "%")))
}

pub(in crate::daemon) fn rendered(bin: &str) -> Option<String> {
    if bin
        .bytes()
        .any(|b| b.is_ascii_control() || matches!(b, b'"' | b'\\' | b'$'))
        || bin.starts_with("/$bunfs/")
    {
        return None;
    }
    let dir = Path::new(bin).parent()?.to_str()?;
    // Split on both sentinels before inserting the path. It can itself
    // contain the literal template directory.
    let (prefix, rest) = TEMPLATE.split_once("/template/bin/hack")?;
    let (middle, suffix) = rest.split_once("/template/bin")?;
    Some(format!(
        "{prefix}{}{middle}{}{suffix}",
        bin.replace('%', "%%"),
        dir.replace('%', "%%")
    ))
}

pub(in crate::daemon) fn unavailable(code: i32, stderr: &str) -> (String, bool) {
    let mut warn = false;
    let first = stderr.trim().lines().next().unwrap_or("");
    let detail = if first.is_empty() {
        format!("exit code {code}")
    } else {
        first.to_owned()
    };
    let lower = detail.to_ascii_lowercase();
    let err = stderr.to_ascii_lowercase();
    let why = if code == 127 {
        "systemctl was not found (no systemd on this host)".into()
    } else if lower.contains("not been booted with systemd")
        || lower.contains("not booted with systemd")
    {
        "this system was not booted with systemd (common in containers and WSL without systemd)"
            .into()
    } else {
        warn = true;
        if [
            "connect to bus",
            "connect to the bus",
            "dbus_session_bus_address",
            "xdg_runtime_dir",
        ]
        .iter()
        .any(|word| err.contains(word))
        {
            format!(
                "no systemd user session is reachable ({detail}); log in through a normal session or enable linger"
            )
        } else {
            format!("systemctl --user failed: {detail}")
        }
    };
    (why, warn)
}

fn ours(program: &str) -> bool {
    let actual = std::env::current_exe().and_then(fs::metadata);
    matches!((actual,fs::metadata(program)),(Ok(a),Ok(b)) if a.dev()==b.dev() && a.ino()==b.ino())
}

pub(in crate::daemon) fn in_unit(pid: i64) -> bool {
    fs::read_to_string(format!("/proc/{pid}/cgroup")).is_ok_and(|s| {
        s.lines()
            .any(|l| l.contains("/user@") && l.trim_end().ends_with("/hackd.service"))
    })
}

// A missing user manager does not prove that an old executable is unmanaged.
pub(in crate::daemon) fn outside_unit(pid: i32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/cgroup")).is_ok_and(|s| outside_hackd_unit(&s))
}

fn outside_hackd_unit(groups: &str) -> bool {
    !groups.is_empty()
        && groups.lines().all(|line| {
            line.splitn(3, ':')
                .nth(2)
                .is_some_and(|path| path.starts_with('/') && !path.contains("/hackd.service"))
        })
}

impl Plan {
    pub fn observe(self, pid: Option<i64>, alive: bool, signal: &AtomicUsize) -> Observation {
        if !self.allowed {
            return Observation::default();
        }
        let unit = settings::read_regular(&self.path, 1024 * 1024)
            .ok()
            .and_then(|b| String::from_utf8(b).ok());
        let (code, _, err) = query(
            "systemctl",
            &["--user", "--no-pager", "show", "--property=Version"],
            signal,
        );
        let uid = unsafe { libc::getuid() }.to_string();
        let (linger, stdout, _) = query(
            "loginctl",
            &["show-user", &uid, "--property=Linger", "--value"],
            signal,
        );
        let mut service = Service {
            manager: "systemd",
            available: code == 0,
            installed: unit.is_some(),
            enabled: None,
            active: false,
            pid: None,
            owns_daemon: false,
            next_step: None,
            summary: String::new(),
            warn: false,
        };
        let mut requires_install = false;
        if code != 0 {
            let (why, warn) = unavailable(code, &err);
            service.warn = warn;
            service.summary =
                format!("unavailable: {why}. hackd runs detached and stops at logout or reboot");
        } else {
            let (rc, props, _) = query(
                "systemctl",
                &[
                    "--user",
                    "--no-pager",
                    "show",
                    "hackd.service",
                    "--property=LoadState,ActiveState,UnitFileState,MainPID,NeedDaemonReload",
                ],
                signal,
            );
            let field = |name: &str| {
                props.lines().rev().find_map(|line| {
                    let (key, value) = line.split_once('=')?;
                    (rc == 0 && key.trim() == name).then_some(value.trim())
                })
            };
            service.enabled = Some(field("UnitFileState") == Some("enabled"));
            service.active = field("ActiveState") == Some("active");
            service.pid = field("MainPID")
                .and_then(|v| v.parse().ok())
                .filter(|n| *n > 0);
            let managed =
                service.active && pid.is_some_and(|p| Some(p) == service.pid || in_unit(p));
            service.owns_daemon = alive && managed;
            requires_install = describe(
                &mut service,
                unit.as_deref(),
                field("ActiveState"),
                alive,
                managed,
                linger == 0 && stdout.trim() == "no",
            );
        }
        Observation {
            service: Some(service),
            launchd: None,
            requires_install,
        }
    }
}

fn describe(
    s: &mut Service,
    unit: Option<&str>,
    state: Option<&str>,
    alive: bool,
    managed: bool,
    linger_off: bool,
) -> bool {
    s.warn = true;
    s.next_step = Some(INSTALL);
    let Some(unit) = unit else {
        s.summary="not installed: hackd stops when the session that started it ends and does not start at login".into();
        return false;
    };
    let bin = match program(unit) {
        Err(()) => {
            s.summary="the unit's ExecStart uses syntax hack does not read (a prefix, specifier or escape), so hack leaves the unit as it is; `hack daemon install` replaces it with hack's unit".into();
            return false;
        }
        Ok(Some(path)) if Path::new(&path).exists() => path,
        Ok(missing) => {
            s.summary = format!(
                "the unit's program no longer exists ({})",
                missing.as_deref().unwrap_or("unreadable ExecStart")
            );
            return false;
        }
    };
    if rendered(&bin).as_deref() != Some(unit) {
        s.summary="the unit file differs from what hack writes (edited, or written by another hack version)".into();
    } else if s.enabled != Some(true) {
        s.summary = "installed but not enabled: hackd will not start at login".into();
    } else if state == Some("failed") {
        s.summary = "hackd.service failed; see: journalctl --user -u hackd.service -n 50".into();
        s.next_step = Some(RESTART);
    } else if alive && !s.owns_daemon {
        s.summary="installed, but the running hackd was started directly, not by systemd, and stops at logout".into();
        s.next_step = Some(RESTART);
    } else if linger_off {
        s.summary="linger is off: hackd stops when your last login session ends and starts again at the next login".into();
        s.next_step = Some("loginctl enable-linger");
    } else {
        let detail = if s.active {
            s.pid
                .map(|n| format!("active (pid {n})"))
                .unwrap_or_else(|| "active".into())
        } else {
            format!("not running ({})", state.unwrap_or("unknown"))
        };
        s.summary = format!("installed, enabled, {detail}");
        s.warn = false;
        s.next_step = None;
    }
    managed && !ours(&bin)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replacement_requires_readable_cgroups_outside_the_daemon_unit() {
        assert!(outside_hackd_unit("0::/\n"));
        assert!(outside_hackd_unit(
            "0::/user.slice/user@1000.service/app.slice/shell.scope\n"
        ));
        for groups in [
            "",
            "0::",
            "malformed",
            "0::/user.slice/user@1000.service/app.slice/hackd.service\n",
            "4:cpu:/\n1:name=systemd:/system.slice/hackd.service/child\n",
        ] {
            assert!(!outside_hackd_unit(groups));
        }
    }

    #[test]
    fn compare_the_unit_without_evaluating_its_program() {
        for bin in [
            "/template/bin/hack",
            "/tmp/with space/100%/hack",
            "/template/bin/other",
        ] {
            let text = rendered(bin).unwrap();
            assert_eq!(program(&text).unwrap().as_deref(), Some(bin));
        }
        assert_eq!(rendered("/template/bin/hack").unwrap(), TEMPLATE);
        for value in [
            "+/hack",
            "%h/hack",
            "sh -c whoami",
            "/bin/$HOME",
            "/hack\nExecStart=/hack",
        ] {
            assert!(program(&format!("ExecStart={value}")).is_err());
        }
    }
}
