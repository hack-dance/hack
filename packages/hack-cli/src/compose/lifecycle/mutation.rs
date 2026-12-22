//! Publish the same opaque serviceMutationId as the TypeScript writer.
//! Its presence invalidates concurrent snapshots. Before dispatch restore
//! the previous exact bytes only if this revision still owns the file.
use super::*;
use crate::{process::uuid, registry_lock, saved::Directory};
use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const FILE: &std::ffi::CStr = c"runtime-state.json";
const LOCK: &std::ffi::CStr = c"runtime-state.json.lock";
fn bytes(dir: &Path) -> Option<Option<String>> {
    let value = launch::document(dir)?;
    if value.is_some() {
        let meta = dir
            .join(".internal/runtime-state.json")
            .symlink_metadata()
            .ok()?;
        // SAFETY: getuid has no preconditions.
        if !meta.is_file()
            || meta.uid() != unsafe { libc::getuid() }
            || meta.nlink() != 1
            || meta.mode() & 0o022 != 0
        {
            return None;
        }
    }
    Some(value)
}

fn replace(
    dir: &Directory,
    root: &Path,
    from: Option<&str>,
    to: &str,
    validate: impl Fn() -> Option<()>,
) -> Option<()> {
    dir.replace(FILE, to.as_bytes(), || {
        validate().ok_or_else(changed)?;
        if bytes(root).as_ref().map(|text| text.as_deref()) != Some(from) {
            return Err(changed());
        }
        Ok(())
    })
    .ok()?;
    (bytes(root)?.as_deref() == Some(to)).then_some(())
}

fn claim(dir: &Directory) -> Option<registry_lock::Claim<'_>> {
    registry_lock::wait::acquire(dir, LOCK, &AtomicUsize::new(0), Duration::from_secs(2)).ok()
}

pub(super) struct Revision {
    view: launch::View,
    dir: Directory,
    root: PathBuf,
    previous: Option<String>,
    staged: Option<String>,
    dispatched: bool,
}

impl Revision {
    pub(super) fn begin(
        selection: &Selection,
        project: Option<&str>,
        starting: &[&str],
        valid: impl Fn() -> Option<()>,
    ) -> Option<Self> {
        let root = selection.project.dir.clone();
        let parent = Directory::hold(&root, false)?;
        parent.ensure_child(c".internal").ok()?;
        let dir = Directory::hold(&root.join(".internal"), false)?;
        let lock = claim(&dir)?;
        valid()?;
        parent.check()?;
        selection.launch.recheck(&root)?;
        let previous = bytes(&root)?;
        let id = uuid().ok()?;
        let mut staged = None;
        if let (Some(raw), Some(project)) = (&previous, project) {
            let mut doc: Value = serde_json::from_str(raw).ok()?;
            if let Some(row) = doc
                .get_mut("entries")?
                .as_array_mut()?
                .iter_mut()
                .find(|v| v["composeProject"] == project)
            {
                if !starting.is_empty() {
                    let next = crate::compose::freshness::Record::updated(
                        &row["envFingerprint"],
                        starting,
                        None,
                    )?;
                    if let Some(value) = next {
                        row["envFingerprint"] = value;
                    } else {
                        row.as_object_mut()?.remove("envFingerprint");
                    }
                }
                row["serviceMutationId"] = Value::String(id);
                let text = serde_json::to_string_pretty(&doc).ok()? + "\n";
                replace(&dir, &root, Some(raw), &text, || {
                    parent.check()?;
                    lock.owns()?;
                    valid()
                })?;
                staged = Some(text);
            }
        }
        drop(lock);
        Some(Self {
            view: selection.launch.view.clone(),
            dir,
            root,
            previous,
            staged,
            dispatched: false,
        })
    }

    /// A full start replaces just this copy. The generation and Docker
    /// fingerprints are published together, before any container creation.
    pub(super) fn launch(scope: &Scope, engine: &launch::Evidence) -> Option<Self> {
        let selection = scope.selection;
        let root = selection.project.dir.clone();
        let parent = Directory::hold(&root, false)?;
        parent.ensure_child(c".internal").ok()?;
        let dir = Directory::hold(&root.join(".internal"), false)?;
        let mut row = engine.launch()?;
        row["composeProject"] = json!(scope.project);
        row["launchComposeBase"] = json!(scope.base);
        row["launchBranch"] = json!(selection.instance.branch);
        row["envProjectName"] = json!(crate::project::slug(&selection.compose.name)?);
        if start::selected_name(scope).is_some() {
            row["pinnedComposeBase"] = json!(scope.base);
        }
        row["envName"] = json!(selection.environment.overlay);
        row["envFingerprint"] = crate::compose::freshness::Record::launch(selection)?;
        let lock = claim(&dir)?;
        let previous = bytes(&root)?;
        let mut doc = match &previous {
            Some(raw) => hack_config_compiler::read_document(raw.as_bytes()).ok()?,
            None => json!({"entries":[]}),
        };
        let rows = doc["entries"].as_array_mut()?;
        let mut profiles = selection.prior_profiles();
        profiles.extend(selection.active_profiles(scope.cmd)?);
        rows.retain(|r| r["composeProject"] != scope.project);
        row["updatedAt"] = json!(output::now());
        row["composeProfiles"] = json!(profiles.into_iter().collect::<Vec<_>>());
        rows.push(row);
        rows.sort_by(|a, b| {
            output::locale_cmp(
                a["composeProject"].as_str().unwrap_or_default(),
                b["composeProject"].as_str().unwrap_or_default(),
            )
        });
        let staged = serde_json::to_string_pretty(&doc).ok()? + "\n";
        replace(&dir, &root, previous.as_deref(), &staged, || {
            parent.check()?;
            lock.owns()?;
            engine.check_settings(&scope.client()).ok()?;
            scope.initial()
        })?;
        drop(lock);
        Some(Self {
            view: selection.launch.view.clone(),
            dir,
            root,
            previous,
            staged: Some(staged),
            dispatched: false,
        })
    }

    pub(super) fn retire(&mut self, scope: &Scope) -> Option<()> {
        let lock = claim(&self.dir)?;
        let Some(ref before) = self.current()? else {
            return Some(());
        };
        let mut doc = hack_config_compiler::read_document(before.as_bytes()).ok()?;
        let rows = doc["entries"].as_array_mut()?;
        let n = rows.len();
        rows.retain(|row| row["composeProject"] != scope.project);
        if rows.len() == n {
            return Some(());
        }
        let text = serde_json::to_string_pretty(&doc).ok()? + "\n";
        replace(&self.dir, &self.root, Some(before), &text, || {
            lock.owns()?;
            self.check()?;
            scope.valid()
        })?;
        self.staged = Some(text);
        Some(())
    }

    pub(super) fn check(&self) -> Option<()> {
        self.current().map(|_| ())
    }
    fn current(&self) -> Option<Option<String>> {
        self.dir.check()?;
        let expected = self.staged.as_deref().or(self.previous.as_deref());
        let observed = bytes(&self.root)?;
        self.view.matches(observed.as_deref(), expected)?;
        Some(observed)
    }

    /// Record labels only after the selected services were observed.
    pub(super) fn record_remotes(&mut self, scope: &Scope) -> Option<()> {
        self.check()?;
        if !scope.remotes.enabled() {
            return Some(());
        }
        self.staged.as_ref()?;
        let lock = claim(&self.dir)?;
        let staged = &self.current()??;
        let mut updated: Value = serde_json::from_str(staged).ok()?;
        let row = updated["entries"]
            .as_array_mut()?
            .iter_mut()
            .find(|r| r["composeProject"] == scope.project)?;
        row["remoteTargets"] = json!(scope.remotes.receipt());
        let text = serde_json::to_string_pretty(&updated).ok()? + "\n";
        replace(&self.dir, &self.root, Some(staged), &text, || {
            lock.owns()?;
            scope.valid()?;
            self.check()
        })?;
        self.staged = Some(text);
        Some(())
    }
    /// Even the only service needs its previous salt after dispatch.
    pub(super) fn applied(
        &mut self,
        scope: &Scope,
        values: &crate::compose::managed::ServiceValues,
    ) -> Option<()> {
        if !self.dispatched {
            return None;
        }
        if self.staged.is_none() {
            return self.check();
        }
        let lock = claim(&self.dir)?;
        let staged = &self.current()??;
        let previous: Value = serde_json::from_str(self.previous.as_ref()?).ok()?;
        let before = previous
            .get("entries")?
            .as_array()?
            .iter()
            .find(|v| v["composeProject"] == scope.project)?;
        // begin removed only the requested digests. An invocation using
        // another overlay cannot refresh them for the stack's saved one.
        if before["envName"] != json!(scope.selection.environment.overlay) {
            scope.held?.check()?;
            return self.check();
        }
        let mut updated: Value = serde_json::from_str(staged).ok()?;
        let row = updated
            .get_mut("entries")?
            .as_array_mut()?
            .iter_mut()
            .find(|v| v["composeProject"] == scope.project)?;
        row["envFingerprint"] = crate::compose::freshness::Record::updated(
            &before["envFingerprint"],
            scope.requested,
            Some((values, &scope.selection.environment)),
        )??;
        let text = serde_json::to_string_pretty(&updated).ok()? + "\n";
        replace(&self.dir, &self.root, Some(staged), &text, || {
            lock.owns()?;
            scope.held?.check()?;
            self.check()
        })?;
        self.staged = Some(text);
        Some(())
    }

    pub(super) fn spawn(
        &mut self,
        command: &mut Command,
        kind: Kind,
        valid: impl Fn() -> Option<()>,
    ) -> Result<Task, Error> {
        let held = claim(&self.dir).ok_or_else(conflict)?;
        valid().ok_or_else(conflict)?;
        held.owns().ok_or_else(conflict)?;
        self.check().ok_or_else(conflict)?;
        let task = Task::start(command, kind)
            .map_err(|_| Error::compose("Unable to start the Docker client."))?;
        self.dispatched = true;
        Ok(task)
    }
}
impl Drop for Revision {
    fn drop(&mut self) {
        if self.dispatched {
            return;
        }
        if let Some(after) = &self.staged
            && let Some(lock) = claim(&self.dir)
            && let Some(Some(current)) = self.current()
        {
            let before = if &current == after {
                self.previous
                    .clone()
                    .unwrap_or_else(|| "{\n  \"entries\": []\n}\n".into())
            } else if let Some(merged) = self.view.restore(&current, self.previous.as_deref()) {
                merged
            } else {
                return;
            };
            let _ = replace(&self.dir, &self.root, Some(&current), &before, || {
                lock.owns()
            });
        }
    }
}
