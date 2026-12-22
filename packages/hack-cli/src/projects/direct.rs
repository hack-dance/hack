//! Gather the registrations implied by this listing before changing the
//! registry. Docker, tmux and project input readers never run under the
//! registry lock. Once publication starts the command cannot transfer.
use super::{checkout, live::Scan, temporary::Temp};
use crate::{
    cli::Invocation,
    compose::Compose,
    inputs,
    project::{self, Project, registration, registry},
    settings,
};
use serde_json::{Value, json};
use std::{
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};
mod family;

struct Source {
    project: Project,
    config: Value,
    family: Option<family::Family>,
}
fn settings_for(project: &Project) -> Option<Value> {
    #[cfg(direct_authored)]
    if let Some(input) = inputs::Authored::select(project, &project.root) {
        if !inputs::absent(&project.dir.join(".internal/native-runs")) {
            return None;
        }
        let doc = hack_config_compiler::read_document(input.text.as_bytes()).ok()?;
        inputs::import_budget(&doc)?;
        return (input.unchanged() && doc.get("schema_version").is_some()).then_some(doc);
    }
    if !project.dir.join("docker-compose.yml").is_file() {
        return None;
    }
    Compose::settings(project, &project.root)
}

impl Source {
    fn current(&self) -> bool {
        let p = &self.project;
        p.unchanged()
            && p.dir.canonicalize().as_ref().ok() == Some(&p.dir)
            && inputs::absent(&p.root.join(".dev"))
            && match &self.family {
                Some(proof) => {
                    proof.current() && checkout::ordinary_inputs(&p.root, &p.dir, false).is_some()
                }
                None => checkout::plain_checkout(&p.root, &p.dir).is_some(),
            }
            && settings_for(p).as_ref() == Some(&self.config)
    }
}

pub(super) fn local(cmd: &Invocation, base: &Path, branch: bool) -> Option<()> {
    if cmd.flag("no-daemon") || branch {
        return Some(());
    }
    let root = base.join("daemon");
    let disabled = settings::non_interactive()?
        || cmd.flag("no-interactive")
        || settings::var("HACK_DAEMON_AUTOSTART_DISABLE")? == "1"
        || !io::stdin().is_terminal();
    (disabled
        && ["hackd.sock", "hackd.socket-path", "hackd.pid"]
            .iter()
            .all(|name| inputs::absent(&root.join(name))))
    .then_some(())
}

pub(super) struct Plan {
    pub data: Value,
    original: Value,
    observed: Option<crate::saved::Record>,
    touched: Vec<Source>,
    removed: Vec<PathBuf>,
    remaining: usize,
}
impl Plan {
    pub fn new(data: &Value, path: &Path) -> Option<Self> {
        let original = if data.is_null() {
            json!({"version":1,"projects":[]})
        } else {
            data.clone()
        };
        if registry::entries(&original).count() != original["projects"].as_array()?.len() {
            return None;
        }
        let observed = if inputs::absent(path) {
            None
        } else {
            let rec = crate::saved::Record::registry(path, project::REGISTRY_LIMIT)?;
            if registry::parse(rec.contents())? != original {
                return None;
            }
            Some(rec)
        };
        Some(Self {
            observed,
            data: original.clone(),
            original,
            touched: Vec::new(),
            removed: Vec::new(),
            remaining: 16 * 1024 * 1024,
        })
    }

    pub fn cwd(&mut self, signal: &AtomicUsize) -> Option<()> {
        // Like the reference, only a Compose checkout is touched here.
        // An authored file ends discovery without registering the current
        // directory, replacing a family member or refreshing its timestamp.
        if let Some(p) = Project::branch_context()? {
            self.add(p, false, signal)?;
        }
        Some(())
    }

    fn add(&mut self, p: Project, live: bool, signal: &AtomicUsize) -> Option<()> {
        if self.touched.len() >= 1024
            || p.dir.canonicalize().ok()? != p.dir
            || !inputs::absent(&p.root.join(".dev"))
        {
            return None;
        }
        checkout::ordinary_inputs(&p.root, &p.dir, false)?;
        let file = inputs::Authored::selected_path(&p, &p.root)
            .unwrap_or_else(|| p.dir.join("hack.config.json"));
        if !inputs::absent(&file) {
            self.remaining = self
                .remaining
                .checked_sub(usize::try_from(file.metadata().ok()?.len()).ok()?)?;
        }
        let config = settings_for(&p)?;
        let path = p.dir.to_str()?;
        let previous = registry::entries(&self.data)
            .find(|(row, _)| row["projectDir"] == path)
            .map(|(row, _)| row.clone());
        let name = match config.get("name") {
            Some(value) => project::selector(value.as_str()?).ok()?,
            None => project::slug(p.root.file_name()?.to_str()?)?,
        };
        if checkout::unlinked(&p.root).is_none() {
            let family = family::Family::touch(&mut self.data, &p, &name, &config, live, signal)?;
            self.touched.push(Source {
                project: p,
                config,
                family: Some(family),
            });
            return Some(());
        }
        if registry::entries(&self.data)
            .any(|(row, registered)| row["projectDir"] != path && name == registered)
        {
            // A checkout without any Git identity cannot share a repository
            // family with this name's owner. A conflict leaves both alone.
            return p
                .root
                .ancestors()
                .all(|root| inputs::absent(&root.join(".git")))
                .then_some(());
        }
        registration::prepare_entry(&mut self.data, &p.root, &p.dir, &config)?;
        // A recent, identical current checkout does not need a timestamp
        // refresh. Live Docker discoveries are explicit upserts.
        if !live
            && let Some(old) = previous
            && family::recent(&old["lastSeenAt"])
        {
            let row = self.data["projects"]
                .as_array_mut()?
                .iter_mut()
                .find(|r| r["projectDir"] == path)?;
            let fresh = row["lastSeenAt"].take();
            row["lastSeenAt"] = old["lastSeenAt"].clone();
            if *row != old {
                row["lastSeenAt"] = fresh;
            }
        }
        self.touched.push(Source {
            project: p,
            config,
            family: None,
        });
        Some(())
    }

    pub fn runtime(&mut self, scan: &Scan, home: &Path, signal: &AtomicUsize) -> Option<()> {
        if scan.available {
            let mut seen = std::collections::HashSet::new();
            for runtime in scan.pool.values() {
                let Some(dir) = runtime.dir() else { continue };
                if !dir.is_absolute()
                    || !matches!(
                        dir.file_name().and_then(|s| s.to_str()),
                        Some(".hack" | ".dev")
                    )
                {
                    continue;
                }
                if inputs::absent(&dir.join("docker-compose.yml")) {
                    continue;
                }
                if seen.insert(dir) {
                    self.add(Project::exact(dir.parent()?, dir)?, true, signal)?;
                }
            }
        }
        let temp = Temp::read(home)?;
        for (row, _) in registry::entries(&self.data) {
            let path = Path::new(row["repoRoot"].as_str()?);
            if temp.dead(path)? {
                self.removed.push(path.to_owned());
            }
        }
        if !self.removed.is_empty() {
            self.data["projects"].as_array_mut()?.retain(|r| {
                !self
                    .removed
                    .iter()
                    .any(|p| r["repoRoot"].as_str().map(Path::new) == Some(p))
            });
        }
        Some(())
    }

    pub fn finish(&self, root: &Path, signal: &AtomicUsize) -> io::Result<()> {
        let changed = || {
            io::Error::other("Project registration changed during listing. Run the command again.")
        };
        let current = || {
            signal.load(Ordering::Relaxed) == 0
                && match &self.observed {
                    Some(rec) => rec.registry_unchanged().is_some(),
                    None => inputs::absent(&root.join("projects.json")),
                }
                && self.touched.iter().all(Source::current)
                && (self.removed.is_empty()
                    || Temp::read(root).is_some_and(|temp| {
                        self.removed
                            .iter()
                            .all(|path| temp.dead(path) == Some(true))
                    }))
        };
        if !current()
            || self
                .touched
                .iter()
                .filter_map(|s| s.family.as_ref())
                .any(|f| !f.verify(signal))
        {
            return Err(changed());
        }
        if self.original == self.data {
            return Ok(());
        }
        let dir = registration::directory(root, true).ok_or_else(changed)?;
        let mut edit = registration::Edit::begin(root, &dir).ok_or_else(changed)?;
        if edit.data != self.original {
            return Err(changed());
        }
        edit.data = self.data.clone();
        edit.publish(current)
    }
}
