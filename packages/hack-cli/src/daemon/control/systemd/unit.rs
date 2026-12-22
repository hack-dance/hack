//! The managed unit has a fixed template. Match it to this actual binary
//! and check all paths the user manager would search before changing it.
use super::{Plan, UNIT, property, query};
use crate::{
    daemon::service::systemd::rendered,
    inputs,
    projects::autostart::TrustedTree,
    saved::{Directory, Record},
    settings,
};
use std::{
    env,
    ffi::CString,
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

pub(super) struct Unit<'a> {
    pub path: &'a Path,
    pub signal: &'a AtomicUsize,
    pub home: PathBuf,
    pub exe: PathBuf,
    pub text: String,
    pub previous: Option<Record>,
}

fn controlled_dir(tree: &mut TrustedTree<'_>, path: &Path) -> Option<()> {
    let d = tree.path(path)?;
    (d.info.is_dir() && tree.tight(&d.info)).then_some(())
}

// An absent directory still needs a parent that only trusted accounts can
// populate. Inspect every load directory, not just the selected unit's.
fn load_paths(tree: &mut TrustedTree<'_>, path: &Path, signal: &AtomicUsize) -> Option<()> {
    let (rc, out, _) = query(
        &["--user", "--no-pager", "show", "--property=UnitPath"],
        signal,
    );
    if rc != 0 {
        return None;
    }
    let mut found = false;
    for item in property(&out, "UnitPath")?.split_whitespace() {
        if item.contains(['\\', '"', '\'']) {
            return None;
        }
        let base = Path::new(item);
        controlled_dir(tree, base)?;
        let unit = base.join(UNIT);
        if unit == path {
            found = true
        } else if !inputs::absent(&unit) {
            return None;
        }
        for name in [
            "service.d",
            "hackd.service.d",
            "hackd.service.requires",
            "hackd.service.wants",
            "hackd.service.upholds",
        ] {
            let extra = base.join(name);
            if !inputs::absent(&extra) {
                controlled_dir(tree, &extra)?;
                if fs::read_dir(extra).ok()?.next().is_some() {
                    return None;
                }
            }
        }
    }
    found.then_some(())
}

impl<'a> Unit<'a> {
    pub fn expected(plan: &'a Plan, signal: &'a AtomicUsize) -> Option<Self> {
        let home = settings::absolute(Path::new(&settings::var("HOME")?))?;
        let exe = env::current_exe().ok()?;
        let name = exe.file_name()?.to_str()?;
        if !(name == "hack" || name.starts_with("hack-")) || exe.to_str()?.contains(':') {
            return None;
        }
        let text = rendered(exe.to_str()?)?;
        let path = &plan.path;
        let previous = if inputs::absent(path) {
            None
        } else {
            Some(Record::registry(path, 1024 * 1024)?)
        };
        if previous
            .as_ref()
            .is_some_and(|r| r.contents() != text.as_bytes())
        {
            return None;
        }
        let unit = Self {
            path,
            signal,
            home,
            exe,
            text,
            previous,
        };
        unit.check()?;
        Some(unit)
    }

    pub fn check(&self) -> Option<()> {
        let mut tree = TrustedTree::new(self.signal, false);
        tree.executable(&self.exe)?;
        let disk = self.exe.metadata().ok()?;
        let active = fs::metadata("/proc/self/exe").ok()?;
        if (disk.dev(), disk.ino()) != (active.dev(), active.ino()) {
            return None;
        }
        let mut search = vec![self.exe.parent()?.to_owned()];
        search.extend(["/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
        search.extend([".local/bin", ".bun/bin", ".hack/bin"].map(|p| self.home.join(p)));
        tree.programs(env::join_paths(search).ok()?.to_str()?)?;
        load_paths(&mut tree, self.path, self.signal)?;
        for dir in self.path.parent()?.ancestors().take(3) {
            controlled_dir(&mut tree, dir)?;
            if !inputs::absent(dir) {
                Directory::hold(dir, false)?;
            }
        }
        tree.finish()?;
        self.unchanged()
    }

    pub fn unchanged(&self) -> Option<()> {
        if let Some(saved) = &self.previous {
            saved.registry_unchanged()
        } else {
            inputs::absent(self.path).then_some(())
        }
    }

    pub fn create(&mut self) -> Option<()> {
        if self.previous.is_some() {
            return self.unchanged();
        }
        let parent = self.path.parent()?;
        let chain: Vec<_> = parent.ancestors().take(3).collect();
        for dir in chain.into_iter().rev() {
            if inputs::absent(dir) {
                let holder = Directory::hold(dir.parent()?, false)?;
                let name = CString::new(dir.file_name()?.as_bytes()).ok()?;
                holder.create_child(&name).ok()?;
            }
            Directory::hold(dir, false)?;
        }
        let holder = Directory::hold(parent, false)?;
        holder
            .publish_project(c"hackd.service", self.text.as_bytes(), None, || {
                self.check().ok_or(std::io::ErrorKind::InvalidData.into())
            })
            .ok()?;
        let installed = Record::registry(self.path, 1024 * 1024)?;
        if installed.contents() != self.text.as_bytes() {
            return None;
        }
        self.previous = Some(installed);
        Some(())
    }

    pub fn remove(&self) -> Option<()> {
        let installed = self.previous.as_ref()?;
        let holder = Directory::hold(self.path.parent()?, false)?;
        self.unchanged()?;
        if !holder.names(c"hackd.service", installed.observed()) {
            return None;
        }
        holder.unlink(c"hackd.service");
        inputs::absent(self.path).then_some(())
    }
}
