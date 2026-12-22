//! Bind the selected home and unit file to the manager's loaded program.
//! A file on disk alone does not identify the daemon systemd will launch.
use super::{Paths, UNIT, property, query, unit::Unit};
use crate::daemon::{api::Api, control::state::State, status};
use hack_runtime_core::provider::DaemonProcess;
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

const PROPERTIES: &str = "--property=LoadState,ActiveState,UnitFileState,MainPID,NeedDaemonReload,FragmentPath,DropInPaths,ExecStart,ExecStartPre,ExecStartPost,ExecStop,ExecStopPost,ExecCondition,Environment,EnvironmentFiles,UnsetEnvironment,PassEnvironment,ExecSearchPath";

fn plain_value(s: &str) -> Option<&str> {
    let plain = if s.starts_with('"') {
        s.strip_prefix('"')?.strip_suffix('"')?
    } else if s.starts_with('\'') {
        s.strip_prefix('\'')?.strip_suffix('\'')?
    } else {
        s
    };
    (!plain.contains(['"', '\'', '\\', '`', '$', '\n', '\r'])).then_some(plain)
}

fn value<'a>(text: &'a str, key: &str) -> Option<Option<&'a str>> {
    let mut values = text
        .lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(name, _)| *name == key);
    let Some((_, raw)) = values.next() else {
        return Some(None);
    };
    if values.next().is_some() {
        return None;
    }
    Some(Some(plain_value(raw)?))
}

fn same_home(root: &Path, home: &Path, manager: &str) -> Option<()> {
    let configured = value(manager, "HACK_HOME")?.filter(|v| !v.trim().is_empty());
    let account = value(manager, "HOME")?
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(crate::projects::autostart::account_home)?;
    if account != home || !account.is_absolute() {
        return None;
    }
    let expected = configured
        .map(PathBuf::from)
        .unwrap_or_else(|| account.join(".hack"));
    (expected == root).then_some(())
}

#[derive(PartialEq, Eq, Debug)]
pub(super) struct Loaded {
    pub pid: Option<i64>,
    pub enabled: bool,
    pub failed: bool,
}

fn loaded(text: &str, unit: &Unit<'_>) -> Option<Loaded> {
    let field = |k: &str| property(text, k);
    let active = field("ActiveState")?;
    let pid = field("MainPID")?.parse::<i32>().ok()?;
    let file = field("UnitFileState")?;
    if !matches!(active, "active" | "inactive" | "failed")
        || pid < 0
        || (active == "active") != (pid > 0)
        || field("NeedDaemonReload")? != "no"
    {
        return None;
    }
    let info = Loaded {
        pid: (pid > 0).then_some(pid.into()),
        enabled: file == "enabled",
        failed: active == "failed",
    };
    if unit.previous.is_none() {
        return (field("LoadState")? == "not-found"
            && active == "inactive"
            && file.is_empty()
            && field("FragmentPath")?.is_empty())
        .then_some(info);
    }
    if field("LoadState")? != "loaded"
        || !matches!(file, "enabled" | "disabled")
        || Path::new(field("FragmentPath")?) != unit.path
    {
        return None;
    }
    for key in [
        "DropInPaths",
        "ExecStartPre",
        "ExecStartPost",
        "ExecStop",
        "ExecStopPost",
        "ExecCondition",
        "EnvironmentFiles",
        "PassEnvironment",
        "ExecSearchPath",
    ] {
        if text.lines().any(|line| {
            line.split_once('=')
                .is_some_and(|(k, v)| k == key && !v.trim().is_empty())
        }) {
            return None;
        }
    }
    let bin = unit.exe.to_str()?;
    let program = field("ExecStart")?;
    let prefix =
        format!("{{ path={bin} ; argv[]={bin} daemon start --foreground ; ignore_errors=no ;");
    if !program.starts_with(&prefix) || program.matches("path=").count() != 1 {
        return None;
    }
    let actual = field("Environment")?;
    let configured = unit
        .text
        .lines()
        .find_map(|x| x.strip_prefix("Environment=\"PATH="))?
        .strip_suffix('"')?
        .replace("%%", "%")
        .replace("%h", unit.home.to_str()?);
    if actual != format!("PATH={configured} HACK_NO_INTERACTIVE=1 HACK_DAEMON_LOGIN_SERVICE=1") {
        return None;
    }
    let removed = unit
        .text
        .lines()
        .find_map(|x| x.strip_prefix("UnsetEnvironment="))?;
    if field("UnsetEnvironment")? != removed {
        return None;
    }
    Some(info)
}

impl Loaded {
    pub fn read(unit: &Unit<'_>, paths: &Paths) -> Option<Self> {
        let (rc, text, _) = query(
            &["--user", "--no-pager", "show", UNIT, PROPERTIES],
            unit.signal,
        );
        if rc != 0 {
            return None;
        }
        let info = loaded(&text, unit)?;
        let (rc, manager, _) = query(&["--user", "show-environment"], unit.signal);
        if rc != 0 {
            return None;
        }
        same_home(paths.root.parent()?, &unit.home, &manager)?;
        unit.unchanged()?;
        Some(info)
    }
    pub fn owns(&self, paths: &Paths, signal: &AtomicUsize) -> Option<()> {
        let state = State::read(paths).ok()?;
        if self.pid != state.pid {
            return None;
        }
        if let Some(pid) = self.pid {
            if !status::running(pid)
                || !paths.can_probe()
                || !Api::owned(paths, pid.try_into().ok()?, signal).compatible()
            {
                return None;
            }
            let _owner = DaemonProcess::capture(pid.try_into().ok()?, &state.sockets).ok()??;
        } else if !state.listeners().ok()?.is_empty() {
            return None;
        }
        state.check(false).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_only_the_two_home_keys_and_reject_ambiguous_values() {
        let ok = |input| {
            same_home(
                Path::new("/fixture/account/.hack"),
                Path::new("/fixture/account"),
                input,
            )
            .is_some()
        };
        assert!(ok(
            "HOME=/fixture/account\nOTHER=x=y\nHACK_HOME=\"/fixture/account/.hack\""
        ));
        for bad in [
            "HOME=/other",
            "HOME=/fixture/account\nHACK_HOME=/other",
            "HOME=/fixture/account\nHOME=/fixture/account",
            "HOME='$dir'",
            "HOME=./relative",
        ] {
            assert!(!ok(bad));
        }
    }
}
