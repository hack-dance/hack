//! Machine settings can grant access only to explicitly listed canonical
//! checkouts. A project name selects a file, never the grant by itself.
use crate::{inputs, project};
use serde_json::Value;
use std::{env, os::unix::fs::MetadataExt, path::Path};

pub(crate) fn directory(name: &str) -> Option<std::path::PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            let home = std::path::PathBuf::from(env::var_os("HOME")?);
            home.is_absolute().then(|| home.join(".config"))
        })?;
    Some(
        base.join("hack/native")
            .join(project::slug(&name.to_lowercase())?),
    )
}

pub(super) fn share_guidance(name: &str, action: &str) -> Option<String> {
    let path = directory(name)?.join("settings.json");
    let file = serde_json::to_string(path.to_str()?).ok()?;
    Some(format!(
        r#"Native {action} requires HACK_NATIVE_SHARED_SOURCE=1 or a project share grant. Set "sharedSource": true and include this checkout's absolute path in "projectRoots" in {file} (version 1, file mode 0600, directory mode 0700). For one command, set HACK_NATIVE_SHARED_SOURCE=1. The share includes ignored files."#
    ))
}

/// Some(None) is absence. An unreadable or untrusted file must be diagnosed
/// by the full settings reader before anything uses the environment override.
pub(crate) fn record(root: &Path, name: &str) -> Option<Option<Value>> {
    let dir = directory(name)?;
    if inputs::absent(&dir) {
        return Some(None);
    }
    let m = dir.symlink_metadata().ok()?;
    // SAFETY: getuid and geteuid have no preconditions.
    let uid = unsafe { libc::getuid() };
    // A differing effective uid must not grant access to another account.
    if uid != unsafe { libc::geteuid() } {
        return None;
    }
    if !m.is_dir() || m.uid() != uid || m.mode() & 0o077 != 0 {
        return None;
    }
    let canonical = dir.canonicalize().ok()?;
    if canonical.starts_with(root) || root.starts_with(&canonical) {
        return None;
    }
    let file = canonical.join("settings.json");
    if inputs::absent(&file) {
        return Some(None);
    }
    let before = file.symlink_metadata().ok()?;
    if !before.is_file()
        || before.uid() != uid
        || before.nlink() != 1
        || before.len() > 65_536
        || before.mode() & 0o077 != 0
    {
        return None;
    }
    let data = inputs::document(&file)??;
    let after = file.symlink_metadata().ok()?;
    if (
        before.dev(),
        before.ino(),
        before.ctime(),
        before.ctime_nsec(),
    ) != (after.dev(), after.ino(), after.ctime(), after.ctime_nsec())
    {
        return None;
    }
    let doc: Value = serde_json::from_str(data.strip_prefix('\u{feff}').unwrap_or(&data)).ok()?;
    let roots = doc.get("projectRoots")?.as_array()?;
    if doc["version"] != 1 || !(1..=16).contains(&roots.len()) {
        return None;
    }
    let mut granted = false;
    for item in roots {
        let path = item.as_str()?;
        if !Path::new(path).is_absolute()
            || path.len() > 4096
            || path.chars().any(|c| c.is_ascii_control())
        {
            return None;
        }
        granted |= Path::new(path).canonicalize().is_ok_and(|p| p == root);
    }
    if !granted {
        return None;
    }
    let end = dir.symlink_metadata().ok()?;
    if (end.dev(), end.ino(), end.ctime(), end.ctime_nsec())
        != (m.dev(), m.ino(), m.ctime(), m.ctime_nsec())
        || dir.canonicalize().ok()? != canonical
    {
        return None;
    }
    Some(Some(doc))
}
