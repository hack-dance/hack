//! Construct the complete assets tree in a private sibling before moving
//! the current one. A release native bundle replaces that subtree in full.
use super::{
    Error, Result,
    archive::{self, Image, Piece},
    check,
    files::{CHANGED, Stamp, present},
};
use crate::saved::Directory;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions, Permissions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

#[derive(PartialEq, Eq, Debug)]
pub(super) struct Tree(BTreeMap<PathBuf, Stamp>);
impl Tree {
    pub fn inspect(root: &Path, signal: &AtomicUsize) -> Result<Self> {
        let mut state = BTreeMap::new();
        let Some(m) = present(root)? else {
            return Ok(Self(state));
        };
        if !m.is_dir() {
            let kind = if m.is_symlink() { "symlink" } else { "entry" };
            return Err(format!("The updater needs a real directory at {}. Move the {kind} aside, create the directory and restore any custom assets as regular files before retrying.",super::super::visible(root)).into());
        }
        for item in walkdir::WalkDir::new(root).follow_root_links(false) {
            check(signal)?;
            let item = item.map_err(|_| Error::from("Could not inspect installed assets."))?;
            let path = item.path();
            let info = path.symlink_metadata()?;
            if !info.is_file() && !info.is_dir() {
                return Err(format!("Found a link or special file at {}. Move this entry outside the assets directory before retrying. Restore any custom assets as regular files.",super::super::visible(path)).into());
            }
            let key = path.strip_prefix(root).map_err(|_| Error::from(CHANGED))?;
            state.insert(key.into(), Stamp::of(&info));
        }
        Ok(Self(state))
    }
    pub fn exists(&self) -> bool {
        !self.0.is_empty()
    }
    pub fn verify(&self, root: &Path, signal: &AtomicUsize) -> Result<()> {
        if *self != Self::inspect(root, signal)? {
            return Err(CHANGED.into());
        }
        Ok(())
    }
}

fn mapped(name: &str) -> Option<PathBuf> {
    if let Some(rel) = name.strip_prefix("assets/") {
        return Some(rel.into());
    }
    (name == "binaries" || name.starts_with("binaries/")).then(|| name.into())
}

enum Source<'a> {
    Installed(&'a Stamp),
    Released(&'a mut Piece),
}

fn directory(path: &Path) -> Result<()> {
    fs::DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
}

pub(super) fn stage(
    current: &Tree,
    old: &Path,
    backup: &Directory,
    image: &mut Image,
    signal: &AtomicUsize,
) -> Result<Tree> {
    let dest = backup
        .claim_child("new-assets")
        .flatten()
        .ok_or("Could not stage release assets.")?;
    let mut dirs = BTreeMap::new();
    let mut files = BTreeMap::new();
    let native = image
        .files
        .keys()
        .chain(image.directories.keys())
        .any(|name| Path::new(name).starts_with("assets/native"));
    for (path, stamp) in &current.0 {
        if path.as_os_str().is_empty() || (native && path.starts_with("native")) {
            continue;
        }
        if stamp.directory() {
            dirs.insert(path.clone(), stamp.mode());
        } else {
            files.insert(path.clone(), Source::Installed(stamp));
        }
    }
    for (name, mode) in &image.directories {
        if let Some(path) = mapped(name) {
            dirs.insert(path, *mode);
        }
    }
    for (name, piece) in &mut image.files {
        if let Some(path) = mapped(name) {
            // A release file may replace a directory in the private copy.
            if dirs.contains_key(&path) {
                dirs.retain(|p, _| !p.starts_with(&path));
                files.retain(|p, _| !p.starts_with(&path));
            }
            files.insert(path, Source::Released(piece));
        }
    }
    for path in dirs
        .keys()
        .cloned()
        .collect::<Vec<_>>()
        .iter()
        .chain(files.keys())
    {
        for parent in path
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
        {
            dirs.entry(parent.to_owned()).or_insert(0o755);
        }
    }
    for path in dirs.keys() {
        check(signal)?;
        directory(&dest.path().join(path))?
    }
    for (name, source) in files {
        check(signal)?;
        let path = dest.path().join(&name);
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        let mode = match source {
            Source::Installed(stamp) => {
                let path = old.join(name);
                let mut file = stamp.open(&path)?;
                archive::copy(&mut file, &mut out, signal)?;
                stamp.verify(&path)?;
                stamp.mode()
            }
            Source::Released(piece) => {
                if archive::copy(&mut piece.file, &mut out, signal)? != piece.digest {
                    return Err(CHANGED.into());
                }
                if name == Path::new("native/hack-vm-agent") {
                    0o755
                } else {
                    piece.mode
                }
            }
        };
        out.set_permissions(Permissions::from_mode(mode))?;
        out.sync_all()?;
    }
    for (name, mode) in dirs.iter().rev() {
        let dir = File::open(dest.path().join(name))?;
        dir.set_permissions(Permissions::from_mode(*mode))?;
        dir.sync_all()?;
    }
    dest.sync()?;
    Tree::inspect(dest.path(), signal)
}
