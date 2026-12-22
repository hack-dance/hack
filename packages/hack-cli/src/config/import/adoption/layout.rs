//! Hold the exact checkout and provenance directories during qualification.
//! A linked worktree or an in-progress switch needs the generation owner.
use super::*;
use crate::{
    compose::AtRest,
    inputs::absent,
    saved::{Directory, private_bytes},
};
use std::os::unix::fs::MetadataExt;

fn hold(path: &Path, private: bool) -> Result<Directory, &'static str> {
    if let Some(dir) = Directory::hold(path, private) {
        return Ok(dir);
    }
    // A mode-specific hint is appropriate only for a directory owned by the
    // caller, at its real path. Do not suggest repairs for redirected names.
    if let Ok(m)=path.symlink_metadata()&&m.is_dir()&&path.canonicalize().ok().as_deref()==Some(path)
        // SAFETY: getuid has no arguments or preconditions.
        && m.uid()==unsafe{libc::getuid()}
        &&(m.mode()&0o022!=0||private&&m.mode()&0o777!=0o700)
    {
        Err(MODE)
    } else {
        Err(UNAVAILABLE)
    }
}
fn entries(path: &Path, forbidden: impl Fn(&str) -> bool) -> Option<()> {
    for (n, item) in path.read_dir().ok()?.enumerate() {
        if n >= 4096 || forbidden(item.ok()?.file_name().to_str()?) {
            return None;
        }
    }
    Some(())
}

pub(super) struct Layout {
    folders: Vec<Directory>,
    internal: bool,
}
impl Layout {
    pub fn select(root: &Path) -> Result<Option<Self>, &'static str> {
        let dir = root.join(".hack");
        let git = root.join(".git");
        let internal = dir.join(".internal");
        if let Some(override_file) = AtRest::inspect(&dir)
            && override_file.repairable()
        {
            return Err(LITERAL);
        }
        let mut folders = vec![hold(root, false)?, hold(&dir, false)?];
        if git.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return Ok(None);
        }
        folders.push(hold(&git, false)?);
        let has_internal = !absent(&internal);
        if has_internal {
            folders.push(hold(&internal, false)?);
            let state = internal.join("legacy-compose-adoption-v1");
            if !absent(&state) {
                folders.push(hold(&state, true)?);
                let ignore = state.join(".gitignore");
                if !absent(&ignore) && private_bytes(&ignore, 2).as_deref() != Some(b"*\n") {
                    return Err(UNAVAILABLE);
                }
                let generations = state.join("generations");
                if !absent(&generations) {
                    folders.push(hold(&generations, true)?);
                }
                return Ok(None);
            }
        }
        let layout = Self {
            folders,
            internal: has_internal,
        };
        if !absent(&dir.join("hack.local.json")) || !absent(&dir.join(".branch")) {
            return Ok(None);
        }
        Ok(Some(layout))
    }

    pub fn check(&self, root: &Path) -> Option<()> {
        for held in &self.folders {
            held.check()?;
        }
        let dir = root.join(".hack");
        if !absent(&dir.join(".internal/legacy-compose-adoption-v1")) {
            return None;
        }
        no_overrides(root, self.internal)
    }
}
pub(super) fn no_overrides(root: &Path, has_internal: bool) -> Option<()> {
    if !absent(&root.join(".hack/hack.toml")) {
        return None;
    }
    for name in [
        "hack.config.toml",
        "hack.toml",
        "hack.config.json",
        "docker-compose.yml",
    ] {
        if !absent(&root.join(".dev").join(name)) {
            return None;
        }
    }
    primary(root, has_internal)
}

/// A published generation names the exact .hack checkout and runs the
/// archived Compose file with an explicit project directory. A .dev file
/// cannot supply settings or select containers for this operation.
pub(super) fn retained(root: &Path) -> Option<()> {
    primary(root, true)
}

fn primary(root: &Path, has_internal: bool) -> Option<()> {
    let dir = root.join(".hack");
    let internal = dir.join(".internal");
    if [
        ".hack/.branch",
        ".hack/hack.local.json",
        ".hack/hack.config.toml",
        ".hack/.internal/extra-hosts.json",
        ".env",
        ".hack/.env",
    ]
    .iter()
    .any(|p| !absent(&root.join(p)))
    {
        return None;
    }
    entries(&dir, |key| {
        key == "hack.env" || key.starts_with("hack.env.")
    })?;
    if has_internal {
        entries(&internal, |key| key.starts_with("compose."))?;
    } else if !absent(&internal) {
        return None;
    }
    Some(())
}
