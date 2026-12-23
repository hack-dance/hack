//! Build privately under the chosen root, then expose the complete .hack
//! directory in one no-replace rename. Keep the registration lock until
//! its pathname and files have been checked again.
use super::{Plan, inputs, project::registration};
use crate::{process::uuid, saved::Directory};
use std::{
    ffi::{CStr, CString},
    fs,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    path::Path,
};

const TARGET: &CStr = c".hack";

fn install(parent: &Directory, source: &CStr) -> Option<()> {
    parent.move_exclusive(source, parent, TARGET).ok()
}

struct Staging {
    dir: Directory,
    files: Vec<(&'static str, String)>,
}
impl Staging {
    fn new(root: &Directory, name: &CStr) -> Option<Self> {
        root.check()?;
        // SAFETY: an exclusive mkdir of one fresh component in the held root.
        if unsafe { libc::mkdirat(root.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
            return None;
        }
        let dir = Directory::hold(&root.path().join(name.to_str().ok()?), false)?;
        Some(Self {
            dir,
            files: Vec::new(),
        })
    }
    fn write(&mut self, name: &'static str, text: String) -> Option<()> {
        let c = CString::new(name).ok()?;
        self.dir
            .publish_project(&c, text.as_bytes(), None, || Ok(()))
            .ok()?;
        self.files.push((name, text));
        Some(())
    }
    fn matches(&self, path: &Path) -> Option<()> {
        let directory = Directory::hold(path, false)?;
        let meta = path.symlink_metadata().ok()?;
        if !self.dir.same_location(&meta)
            || fs::read_dir(path).ok()?.count() != self.files.len() + 1
        {
            return None;
        }
        let marker = path.join(".hack-staging/.gitignore");
        if crate::saved::private_bytes(&marker, 2)?.as_slice() != b"*\n"
            || fs::read_dir(marker.parent()?).ok()?.count() != 1
        {
            return None;
        }
        for (name, text) in &self.files {
            let file = path.join(name);
            if file.symlink_metadata().ok()?.nlink() != 1
                || crate::settings::read_regular(&file, text.len())
                    .ok()?
                    .as_slice()
                    != text.as_bytes()
            {
                return None;
            }
        }
        directory.check()
    }
}
impl Drop for Staging {
    fn drop(&mut self) {
        // After a successful rename the old name no longer refers to us.
        if self.dir.check().is_none() {
            return;
        }
        let path = self.dir.path();
        for (name, text) in &self.files {
            let file = path.join(name);
            if self.dir.check().is_some()
                && crate::settings::read_regular(&file, text.len())
                    .is_ok_and(|data| data == text.as_bytes())
                && let Ok(name) = CString::new(*name)
            {
                self.dir.unlink(&name)
            }
        }
        if self.dir.check().is_some()
            && let Some(marker) = Directory::hold(&path.join(".hack-staging"), true)
        {
            if crate::saved::private_bytes(&marker.path().join(".gitignore"), 2).as_deref()
                == Some(b"*\n")
            {
                marker.unlink(c".gitignore");
            }
            if marker.check().is_some() {
                let _ = fs::remove_dir(marker.path());
            }
        }
        if self.dir.check().is_some() {
            let _ = fs::remove_dir(path);
        }
    }
}

pub(super) fn create(
    plan: &Plan,
    root: &Directory,
    config: String,
    compose: Option<String>,
    stable: impl Fn() -> Option<()>,
) -> Option<()> {
    let destination = root.path().join(".hack");
    let home = registration::home()?;
    let registry = registration::directory(&home, true)?;
    let mut edit = registration::Edit::begin(&home, &registry)?;
    let values = serde_json::from_str(&config).ok()?;
    edit.prepare(root.path(), &destination, &values)?;
    stable()?;
    let name = CString::new(format!(".hack.init.{}", uuid().ok()?)).ok()?;
    let mut stage = Staging::new(root, &name)?;
    stage.write(".gitignore", include_str!("ignore.in").into())?;
    stage.write("README.md", plan.readme())?;
    stage.write(
        "hack.env.default.yaml",
        include_str!("environment.in").into(),
    )?;
    if let Some(text) = compose {
        stage.write("docker-compose.yml", text)?;
    }
    stage.write("hack.config.json", config)?;
    stage.dir.ensure_child(c".hack-staging").ok()?;
    let marker = Directory::hold(&stage.dir.path().join(".hack-staging"), true)?;
    marker.replace(c".gitignore", b"*\n", || Ok(())).ok()?;
    marker.sync().ok()?;
    stage.dir.sync().ok()?;
    stage.matches(stage.dir.path())?;
    edit.current()?;
    stable()?;
    if !inputs::absent(&destination) {
        return None;
    }
    install(root, &name)?;
    root.sync().ok()?;
    edit.publish(|| root.check().is_some() && stage.matches(&destination).is_some())
        .ok()?;
    registry.sync().ok()
}
