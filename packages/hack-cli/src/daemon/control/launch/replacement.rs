//! A directly started replacement runs helpers by name. Check the service
//! search path before stopping a working daemon and again before spawning.
use crate::{daemon::service, output, projects::autostart::TrustedTree, settings};
use std::{env, path::Path, sync::atomic::AtomicUsize};

fn search(exe: &Path) -> Option<String> {
    let raw = settings::var("HOME")?;
    let home = Path::new(&raw);
    if !home.is_absolute() || !exe.is_absolute() {
        return None;
    }
    let home = settings::absolute(home)?;
    #[cfg(target_os = "linux")]
    let path = service::systemd_path(&home, exe);
    #[cfg(target_os = "macos")]
    let path = service::launchd_path(&home);
    path
}

fn check(exe: &Path, signal: &AtomicUsize) -> Result<String, String> {
    let mut tree = TrustedTree::new(signal, false);
    tree.executable(exe).ok_or("unverified executable")?;
    #[cfg(target_os = "linux")]
    {
        use std::{fs, os::unix::fs::MetadataExt};
        let identity = |path: &Path| fs::metadata(path).ok().map(|m| (m.dev(), m.ino()));
        let active = identity(Path::new("/proc/self/exe")).ok_or("unverified executable")?;
        if identity(exe) != Some(active) {
            return Err("executable changed".into());
        }
    }
    let search = search(exe).ok_or("invalid service directory")?;
    for dir in search.split(':') {
        tree.programs(dir).ok_or_else(|| {
            format!(
                "check the ownership and permissions of {} and its programs",
                output::label(dir)
            )
        })?;
    }
    tree.finish()
        .ok_or("could not verify service permissions")?;
    Ok(search)
}

pub(in crate::daemon::control) fn prepare(signal: &AtomicUsize) -> Result<String, String> {
    let exe = env::current_exe().map_err(|_| "Cannot locate this installation")?;
    check(&exe, signal).map_err(|why| format!("Keeping the running hackd: unsafe PATH or executable ({why}). Fix the installation and retry."))
}

pub(super) fn unchanged(exe: &Path, path: &str, signal: &AtomicUsize) -> bool {
    check(exe, signal).as_deref() == Ok(path)
}

#[test]
fn service_search_preserves_spaces_and_rejects_injected_directories() {
    let home = Path::new("/fixture/test account");
    let ambiguous = Path::new("/fixture/account:/tmp");
    assert_eq!(
        service::launchd_path(home).as_deref(),
        Some(
            "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/fixture/test account/.bun/bin:/fixture/test account/.hack/bin"
        )
    );
    assert!(service::launchd_path(ambiguous).is_none());
    #[cfg(target_os = "linux")]
    {
        let exe = Path::new("/opt/cli/bin/hack");
        assert_eq!(
            service::systemd_path(home, exe).as_deref(),
            Some(
                "/opt/cli/bin:/usr/local/bin:/usr/bin:/bin:/fixture/test account/.local/bin:/fixture/test account/.bun/bin:/fixture/test account/.hack/bin"
            )
        );
        assert!(service::systemd_path(ambiguous, exe).is_none());
        assert!(service::systemd_path(home, Path::new("/opt/x:/tmp/hack")).is_none());
    }
}
