//! A command that found an unambiguous checkout refreshes the existing
//! project list. Keep registration optional. Never adopt a different
//! checkout, change autostart, or repair old permissions during a touch.
mod branch_registration;
use super::{Project, REGISTRY_LIMIT, registry};
use crate::{
    inputs, output, registry_lock,
    saved::{Directory, Record},
    settings,
};
pub(crate) use branch_registration::remember;
use hack_runtime_core::Hex;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::{io, path::Path};

/// Create an absent registry home only through its already-owned parent.
/// This never repairs an existing directory or changes its permissions.
pub(crate) fn directory(root: &Path, create: bool) -> Option<Directory> {
    if create && inputs::absent(root) {
        let parent = Directory::hold(root.parent()?, false)?;
        let name = std::ffi::CString::new(root.file_name()?.as_encoded_bytes()).ok()?;
        parent.ensure_child(&name).ok()?;
    }
    Directory::hold(root, false)
}

/// Every writer selects from the locked registry. Validate its original
/// inode and contents immediately before the one atomic replacement.
pub(crate) struct Edit<'a> {
    directory: &'a Directory,
    lock: registry_lock::Claim<'a>,
    file: std::path::PathBuf,
    original: Option<Record>,
    pub data: Value,
}
impl<'a> Edit<'a> {
    pub(crate) fn begin(root: &Path, directory: &'a Directory) -> Option<Self> {
        let lock = registry_lock::try_claim(directory, c"projects.json.lock").ok()?;
        Self::held(root, directory, lock)
    }
    pub(crate) fn wait(
        root: &Path,
        directory: &'a Directory,
        signal: &std::sync::atomic::AtomicUsize,
    ) -> Option<Self> {
        let lock = registry_lock::wait::acquire(
            directory,
            c"projects.json.lock",
            signal,
            std::time::Duration::from_secs(2),
        )
        .ok()?;
        Self::held(root, directory, lock)
    }
    fn held(root: &Path, directory: &'a Directory, lock: registry_lock::Claim<'a>) -> Option<Self> {
        let file = root.join("projects.json");
        let original = if inputs::absent(&file) {
            None
        } else {
            Some(Record::registry(&file, REGISTRY_LIMIT)?)
        };
        let data = match original.as_ref() {
            None => json!({"version":1,"projects":[]}),
            Some(record) => hack_config_compiler::read_document(record.contents()).ok()?,
        };
        if data["version"] != 1
            || registry::entries(&data).count() != data["projects"].as_array()?.len()
        {
            return None;
        }
        Some(Self {
            directory,
            lock,
            file,
            original,
            data,
        })
    }
    pub(crate) fn publish(&self, current: impl FnOnce() -> bool) -> io::Result<()> {
        let text = serde_json::to_string_pretty(&self.data)? + "\n";
        if text.len() > REGISTRY_LIMIT {
            return Err(io::Error::other("projects registry too large"));
        }
        self.directory
            .replace(c"projects.json", text.as_bytes(), || {
                if !current() || self.current().is_none() {
                    return Err(io::Error::other("project registration changed"));
                }
                Ok(())
            })
    }
}

pub(crate) fn home() -> Option<std::path::PathBuf> {
    if let Some(dir) = settings::activated_cli_home().ok()? {
        return Some(dir);
    }
    Some(settings::config_path()?.parent()?.to_owned())
}

pub(crate) fn touch(project: &Project, settings: &Value) -> Option<()> {
    touch_at(&home()?, project, settings, false)
}

pub(crate) fn touch_branch(project: &Project, settings: &Value) -> Option<()> {
    touch_at(&home()?, project, settings, true)
}

fn project_name(repo_root: &Path, settings: &Value) -> Option<String> {
    let name = match settings.get("name") {
        Some(name) => super::selector(name.as_str()?).ok()?,
        None => super::slug(repo_root.file_name()?.to_str()?)?,
    };
    Some(name)
}

pub(crate) fn touch_compose(project: &Project, settings: &Value) -> Option<()> {
    touch_at(settings::config_path()?.parent()?, project, settings, false)
}

pub(crate) fn authored_up(
    root: &Path,
    cmd: &crate::cli::Invocation,
    project: &Project,
    doc: &Value,
    signal: &std::sync::atomic::AtomicUsize,
    current: impl FnOnce() -> Option<()>,
) -> Option<()> {
    let file = inputs::Authored::select(project, project.origin(cmd))?;
    if &hack_config_compiler::read_document(file.text.as_bytes()).ok()? != doc {
        return None;
    }
    ready_up(root, cmd, project, doc, signal, || {
        current()?;
        file.unchanged().then_some(())
    })
}

/// A confirmed Native start can introduce a checkout without init.
/// Insert only. A name borrowed from another home, an existing checkout
/// (including its login policy), or a linked worktree belongs to its owner.
/// Registration is optional once the runtime has accepted the request.
pub(crate) fn ready_up(
    root: &Path,
    cmd: &crate::cli::Invocation,
    project: &Project,
    doc: &Value,
    signal: &std::sync::atomic::AtomicUsize,
    current: impl FnOnce() -> Option<()>,
) -> Option<()> {
    if cmd.path != "up" || cmd.value("project").is_some() || project.registered_id().is_some() {
        return None;
    }
    let name = project_name(&project.root, doc)?;
    if !crate::projects::autostart::change::primary(&project.root, signal)? {
        return None;
    }
    let directory = directory(root, true)?;
    let mut edit = Edit::wait(root, &directory, signal)?;
    if !matches!(
        super::named::find(&edit.data, &name),
        Err(super::Lookup::Missing)
    ) || registry::entries(&edit.data).any(|(row, _)| {
        row["repoRoot"].as_str().map(Path::new) == Some(project.root.as_path())
            || row["projectDir"].as_str().map(Path::new) == Some(project.dir.as_path())
    }) {
        return None;
    }
    edit.prepare(&project.root, &project.dir, doc)?;
    edit.publish(|| {
        crate::projects::autostart::change::primary(&project.root, signal) == Some(true)
            && inputs::absent(&project.root.join(".dev"))
            && project.unchanged()
            && current().is_some()
            && crate::process::interrupted_exit(signal).is_none()
    })
    .ok()
}

fn touch_at(root: &Path, project: &Project, settings: &Value, branch: bool) -> Option<()> {
    let directory = directory(root, true)?;
    let mut edit = Edit::begin(root, &directory)?;
    if project.dir.canonicalize().ok()? != project.dir
        || project.root.canonicalize().ok()? != project.root
    {
        return None;
    }
    let current = || {
        project.unchanged()
            && (!branch
                || crate::compose::Compose::settings(project, &project.root).as_ref()
                    == Some(settings))
    };
    if branch {
        current().then_some(())?;
        let name = project_name(&project.root, settings)?;
        match super::named::find(&edit.data, &name) {
            Ok(row) if row["projectDir"].as_str()? != project.dir.to_str()? => {
                return branch_registration::other_checkout(&mut edit, project, &name, current);
            }
            Ok(_) | Err(super::Lookup::Missing) => {}
            Err(_) => return None,
        }
    }
    edit.prepare(&project.root, &project.dir, settings)?;
    edit.publish(current).ok()
}

impl Edit<'_> {
    pub(crate) fn prepare(&mut self, repo_root: &Path, dir: &Path, settings: &Value) -> Option<()> {
        if registry::entries(&self.data).any(|(row, _)| {
            row["projectDir"].as_str().map(Path::new) == Some(dir)
                && (row.get("autostart").is_some() || row.get("worktrees").is_some())
        }) {
            return None;
        }
        prepare_entry(&mut self.data, repo_root, dir, settings)
    }
    pub(crate) fn current(&self) -> Option<()> {
        self.lock.owns()?;
        match &self.original {
            Some(rec) => rec.registry_unchanged(),
            None => inputs::absent(&self.file).then_some(()),
        }
    }
}

pub(crate) fn prepare_entry(
    doc: &mut Value,
    repo_root: &Path,
    dir: &Path,
    settings: &Value,
) -> Option<()> {
    let path = dir.to_str()?;
    let repo = repo_root.to_str()?;
    let name = project_name(repo_root, settings)?;
    let dev = settings
        .get("dev_host")
        .or_else(|| settings.get("devHost"))
        .and_then(Value::as_str)
        .map(settings::trim)
        .filter(|s| !s.is_empty());
    let now = output::now();
    let rows = doc["projects"].as_array_mut()?;
    let mut index = None;
    for (i, row) in rows.iter().enumerate() {
        if row["projectDir"] == path {
            if index.replace(i).is_some()
                || row
                    .get("worktrees")
                    .is_some_and(|w| !w.as_array().is_some_and(Vec::is_empty))
            {
                return None;
            }
        } else if row["name"].as_str()?.eq_ignore_ascii_case(&name)
            || row["worktrees"]
                .as_array()
                .is_some_and(|items| items.iter().any(|w| w["path"] == repo))
        {
            return None;
        }
    }
    let index = match index {
        Some(i) => i,
        None => {
            // v1 project identifier. This is a display key, never ownership evidence.
            let id = format!("{:x}", Hex(Sha1::digest(format!("{name}\n{path}"))));
            let id = &id[..12];
            if rows.iter().any(|row| row["id"] == id) {
                return None;
            }
            rows.push(json!({"id":id,"createdAt":now,"projectDir":path}));
            rows.len() - 1
        }
    };
    let row = &mut rows[index];
    row.as_object_mut()?.remove("worktrees");
    row["repoRoot"] = json!(repo);
    row["projectDirName"] = json!(dir.file_name()?.to_str()?);
    row["name"] = json!(name);
    row["lastSeenAt"] = json!(now);
    if let Some(host) = dev {
        row["devHost"] = json!(host)
    }

    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cli::CLI, saved::direct::tests::fixture};
    use std::{fs, sync::atomic::AtomicUsize};

    #[test]
    fn ready_authored_up_only_inserts_an_unclaimed_checkout() {
        let (_base, p, home) = fixture();
        let root = home.join("selected");
        let registry = root.join("projects.json");
        let signal = AtomicUsize::new(0);
        let doc = json!({"schema_version":1,"name":"shop-app","services":{"web":{"image":"busybox:1.37"}}});
        let command = |action: &str| {
            CLI.parse(&[action, "--path", p.root.to_str().unwrap()].map(Into::into))
                .unwrap()
        };
        let up = command("up");
        let remember = || authored_up(&root, &up, &p, &doc, &signal, || Some(()));
        // A Compose-file checkout never enters the authored registration path.
        assert!(remember().is_none());
        fs::remove_file(p.dir.join("docker-compose.yml")).unwrap();
        let file = p.dir.join("hack.config.json");
        fs::write(&file, doc.to_string()).unwrap();
        for action in ["down", "restart"] {
            assert!(authored_up(&root, &command(action), &p, &doc, &signal, || Some(())).is_none());
        }
        assert!(authored_up(&root, &up, &p, &doc, &signal, || None).is_none());
        assert!(
            authored_up(&root, &up, &p, &doc, &signal, || {
                fs::write(&file, r#"{"schema_version":1,"name":"replacement"}"#).unwrap();
                Some(())
            })
            .is_none()
        );
        assert!(!registry.exists());
        fs::write(&file, doc.to_string()).unwrap();
        remember().unwrap();
        let saved = registry::read(&registry).unwrap();
        let row = &saved["projects"][0];
        assert_eq!(row["name"], "shop-app");
        assert_eq!(row["repoRoot"], json!(p.root));
        assert!(row.get("autostart").is_none());
        let preserve = |row: &Value| {
            let bytes = serde_json::to_vec(&json!({"version":1,"projects":[row]})).unwrap();
            fs::write(&registry, &bytes).unwrap();
            assert!(remember().is_none());
            assert_eq!(fs::read(&registry).unwrap(), bytes);
        };
        preserve(row);
        let mut existing = row.clone();
        existing["id"] = json!("other-id");
        existing["name"] = json!("renamed");
        existing["autostart"] = json!({"branch":null,"paused":true});
        preserve(&existing);
        existing["repoRoot"] = json!(home);
        existing["projectDir"] = json!(home.join(".hack"));
        existing["worktrees"] = json!([{"path":p.root,"lastSeenAt":"now"}]);
        preserve(&existing);
        existing.as_object_mut().unwrap().remove("worktrees");
        existing["name"] = json!("Shop_App");
        preserve(&existing);
        assert!(!home.join("projects.json").exists());
    }
}
