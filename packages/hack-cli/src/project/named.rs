//! Native runtime callers must keep the same checkout through launch, stop
//! and recovery. A later activity write may replace the registry file without
//! changing the registration. Check the identity, not the file's timestamp.
use super::{Project, REGISTRY_LIMIT, registry, selector, slug};
use crate::{cli::Invocation, saved::Record, settings};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Binding {
    path: PathBuf,
    name: String,
    id: String,
    retained: bool,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Lookup {
    Both,
    Changed,
    Missing,
    DuplicateName,
    DuplicateId(String),
}

pub(super) fn find<'a>(rows: &'a Value, name: &str) -> Result<&'a Value, Lookup> {
    let mut matches =
        registry::entries(rows).filter(|(_, candidate)| slug(candidate).as_deref() == Some(name));
    let (row, _) = matches.next().ok_or(Lookup::Missing)?;
    if matches.next().is_some() {
        return Err(Lookup::DuplicateName);
    }
    if registry::entries(rows)
        .filter(|(other, _)| other["id"] == row["id"])
        .nth(1)
        .is_some()
    {
        return Err(Lookup::DuplicateId(
            row["id"].as_str().unwrap_or_default().into(),
        ));
    }
    Ok(row)
}

impl Binding {
    fn read(path: &Path) -> Option<Value> {
        let record = Record::registry(path, REGISTRY_LIMIT)?;
        let rows = registry::parse(record.contents())?;
        record.registry_unchanged()?;
        (!rows.is_null()).then_some(rows)
    }

    fn identifies(&self, project: &Project, row: &Value) -> bool {
        row["id"] == self.id
            && row["projectDirName"] == ".hack"
            && row["repoRoot"].as_str().map(Path::new) == Some(&project.root)
            && row["projectDir"].as_str().map(Path::new) == Some(&project.dir)
    }

    pub(super) fn unchanged(&self, project: &Project) -> Option<()> {
        let rows = Self::read(&self.path)?;
        (self.identifies(project, find(&rows, &self.name).ok()?)
            && (self.retained || !super::has_inputs(&project.root.join(".dev"))))
        .then_some(())
    }
}

impl Project {
    pub(crate) fn origin<'a>(&'a self, cmd: &'a Invocation) -> &'a Path {
        self.resolve_origin(cmd, false)
    }

    /// Read-only engine selection must still see existing Compose data and
    /// an explicit engine setting before Native can refuse a linked checkout.
    /// This path alone never authorizes a pull.
    pub(crate) fn engine_origin<'a>(&'a self, cmd: &'a Invocation) -> &'a Path {
        self.resolve_origin(cmd, true)
    }

    fn resolve_origin<'a>(&'a self, cmd: &'a Invocation, inventory: bool) -> &'a Path {
        if cmd.value("project").is_some() {
            return &self.root;
        }
        let start =
            Self::input_start(cmd).unwrap_or_else(|| Path::new(cmd.value("path").unwrap_or(".")));
        // A pull may name the checkout through a parent alias (for example,
        // /tmp on macOS). Keep the selected root and its input directory
        // physical. Never shorten a nested start past an adoption marker.
        if cmd.path == "pull"
            && cmd.value("path").is_some()
            && start != self.root
            // A trailing slash or "/." makes lstat follow the last link.
            // Inspect the last component itself before accepting a parent alias.
            && start.components().as_path().symlink_metadata().is_ok_and(|m| m.is_dir() || (inventory && m.is_symlink()))
            && start.canonicalize().ok().as_deref() == Some(self.root.as_path())
        {
            return &self.root;
        }
        start
    }

    /// Adoption can still own the selected .hack directory after publication
    /// was interrupted or a different .dev project appeared alongside it.
    /// Resolve only the recorded checkout, never another project by ancestry.
    pub(super) fn named_adoption(cmd: &Invocation, raw: &str) -> Option<Self> {
        if settings::pending_candidate() || cmd.value("path").is_some_and(|s| !s.is_empty()) {
            return None;
        }
        let name = selector(raw).ok()?;
        let path = settings::config_path()?.with_file_name("projects.json");
        let rows = Binding::read(&path)?;
        let row = find(&rows, &name).ok()?;
        let root = Path::new(row["repoRoot"].as_str()?);
        if !root.is_absolute() {
            return None;
        }
        let mut project = Self::locate(root, true, true).ok()?;
        let registration = Binding {
            path,
            name,
            id: row["id"].as_str()?.into(),
            retained: true,
        };
        if !registration.identifies(&project, row) {
            return None;
        }
        registration.unchanged(&project)?;
        project.registration = Some(registration);
        Some(project)
    }

    /// A borrowed candidate registration needs the cross-home resolver.
    /// No ancestor search, stale alias, or caller directory can stand in for
    /// a missing named checkout.
    pub(crate) fn select_bound(cmd: &Invocation) -> Option<Result<Self, Lookup>> {
        let Some(raw) = cmd.value("project") else {
            return Some(Ok(Self::select(cmd).ok()?));
        };
        if settings::pending_candidate() {
            return None;
        }
        if cmd.value("path").is_some_and(|s| !s.is_empty()) {
            return Some(Err(Lookup::Both));
        }
        let name = selector(raw).ok()?;
        let path = settings::config_path()?.with_file_name("projects.json");
        Self::registered_at(path, name)
    }

    /// Candidate launchers can borrow a caller's registration. Check both
    /// homes for ambiguity before binding to the selected checkout.
    pub(crate) fn select_direct(cmd: &Invocation) -> Option<Self> {
        if !settings::pending_candidate() || cmd.value("project").is_none() {
            return Self::select_bound(cmd)?.ok();
        }
        let project = Self::select(cmd).ok()?;
        let name = selector(cmd.value("project")?).ok()?;
        let caller = settings::config_path()?.with_file_name("projects.json");
        if let Some(managed) = settings::activated_cli_home().ok()? {
            let registry = managed.join("projects.json");
            if registry != caller {
                match Self::registered_at(registry, name.clone())? {
                    Ok(row) => return (row.root == project.root).then_some(row),
                    Err(Lookup::Missing) => {}
                    Err(_) => return None,
                }
            }
        }
        let row = Self::registered_at(caller, name)?.ok()?;
        (row.root == project.root).then_some(row)
    }

    fn registered_at(path: PathBuf, name: String) -> Option<Result<Self, Lookup>> {
        if path
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Some(Err(Lookup::Missing));
        }
        let rows = Binding::read(&path)?;
        let row = match find(&rows, &name) {
            Ok(row) => row,
            Err(problem) => return Some(Err(problem)),
        };
        let root = Path::new(row["repoRoot"].as_str()?);
        let dir = Path::new(row["projectDir"].as_str()?);
        let mut project = Self::exact(root, dir)?;
        let registration = Binding {
            path,
            name,
            id: row["id"].as_str()?.into(),
            retained: false,
        };
        if !registration.identifies(&project, row) || super::has_inputs(&root.join(".dev")) {
            return None;
        }
        project.registration = Some(registration);
        Some(if project.unchanged() {
            Ok(project)
        } else {
            Err(Lookup::Changed)
        })
    }

    /// A candidate may resolve a caller's --project name for this command,
    /// but that name cannot create a login registration in a different home.
    pub(crate) fn borrowed_registration(&self) -> Option<bool> {
        let Some(binding) = &self.registration else {
            return Some(false);
        };
        Some(binding.path != super::registration::home()?.join("projects.json"))
    }

    pub(crate) fn registered_id(&self) -> Option<&str> {
        self.registration.as_ref().map(|r| r.id.as_str())
    }

    /// Match the private parent/worker handshake even when a name is deleted
    /// and re-created at the same path with a different registration ID.
    pub(crate) fn registration_identity(&self) -> Option<[u8; 32]> {
        let binding = self.registration.as_ref()?;
        let mut digest = Sha256::new();
        for field in [
            binding.path.as_os_str().as_encoded_bytes(),
            binding.name.as_bytes(),
            binding.id.as_bytes(),
        ] {
            digest.update(field.len().to_le_bytes());
            digest.update(field);
        }
        for (dev, ino) in [self.root_id, self.dir_id] {
            digest.update(dev.to_le_bytes());
            digest.update(ino.to_le_bytes());
        }
        Some(digest.finalize().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::OpenOptionsExt};

    #[test]
    fn only_the_selected_registration_and_checkout_define_launch_identity() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("h-named-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let dir = root.join(".hack");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("hack.config.json"), "{}").unwrap();
        let path = root.join("projects.json");
        let save = |id: &str, seen: &str| {
            let file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(root.join("pending"))
                .unwrap();
            serde_json::to_writer(
                file,
                &serde_json::json!({"version":1,"projects":[{
                    "id":id,"name":"Dev_One","projectDir":dir,"repoRoot":root,
                    "projectDirName":".hack","lastSeenAt":seen,"createdAt":"start"
                }]}),
            )
            .unwrap();
            fs::rename(root.join("pending"), &path).unwrap();
        };
        let read = || {
            Project::registered_at(path.clone(), "dev-one".into())
                .unwrap()
                .unwrap()
        };
        save("first", "day one");
        let original = read();
        let identity = original.registration_identity().unwrap();
        save("first", "day two");
        assert!(original.unchanged());
        assert_eq!(read().registration_identity(), Some(identity));
        save("replacement", "day two");
        assert!(!original.unchanged());
        assert_ne!(read().registration_identity(), Some(identity));
        save("first", "day two");
        fs::rename(&dir, root.join("previous")).unwrap();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("hack.config.json"), "{}").unwrap();
        assert!(!original.unchanged());
        assert_ne!(read().registration_identity(), Some(identity));
        fs::remove_dir_all(root).unwrap();
    }
}
