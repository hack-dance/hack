//! Apply is resumable across both publication gaps: a target can already
//! contain its payload, or the manifest can already record that target.
use super::{
    journal::{FileState, Journal, Kind, Publication},
    plan::Plan,
    snapshot::Snapshot,
    storage::{self, Lock, component, invalid},
    *,
};
use crate::registry_lock::wait;
use std::ffi::CString;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Complete<'a> {
    status: &'static str,
    journal_path: &'a Path,
    manifest_path: Option<&'a Path>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload_cleanup: Option<&'static str>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Applied<'a> {
    payload_cleanup: &'static str,
    status: &'static str,
    journal_path: &'a Path,
    manifest_path: &'a Path,
}

impl Journal {
    pub(super) fn scope(&self, ctx: &Context) -> Outcome<()> {
        let dir = &ctx.project.project_dir;
        let mut allowed: BTreeSet<_> = [
            "hack.config.json",
            "hack.env.json",
            "docker-compose.yml",
            ".env",
            ".gitignore",
            ".hack-staging/.gitignore",
            "hack.env.default.yaml",
            "hack.env.local.yaml",
        ]
        .iter()
        .map(|s| dir.join(s))
        .collect();
        allowed.insert(ctx.home.join("hack.config.json"));
        let mut removable = BTreeSet::from([dir.join(".env")]);
        for name in &self.overlay_names {
            if resolve::overlay(name).flatten().as_deref() != Some(name)
                || name == "local"
                || dotenv::excluded(name)
            {
                return Err(refuse());
            }
            removable.insert(dir.join(format!(".env.{name}")));
            allowed.insert(dir.join(format!(".env.{name}")));
            for suffix in ["yaml", "local.yaml"] {
                allowed.insert(dir.join(format!("hack.env.{name}.{suffix}")));
            }
        }
        if self.declared() {
            let root = &ctx.project.project_root;
            if let Some(store) = &self.store {
                contract::verify_store(ctx, store)?;
                allowed.insert(store.path.clone());
                allowed.insert(store.key_path.clone());
            }
            allowed.insert(root.join(".gitignore"));
            allowed.insert(root.join(".hack.secret.key"));
            allowed.insert(root.join(".hack-staging/.gitignore"));
            allowed.insert(dir.join("hack.toml"));
            removable.insert(dir.join("hack.env.json"));
            for source in &self.sources {
                if journal::edit_path(dir, &source.path) {
                    allowed.insert(source.path.clone());
                }
            }
        }
        let root = &ctx.project.project_root;
        let mut targets = BTreeSet::new();
        for w in &self.writes {
            let p = &w.after.path;
            let dest = match w.kind {
                Kind::Key => {
                    self.declared()
                        && *p == root.join(".hack.secret.key")
                        && w.before.sha256.is_none()
                        && w.after.mode == Some(0o600)
                }
                Kind::Config => self.declared() && *p == dir.join("hack.config.json"),
                Kind::Compose => *p == dir.join("docker-compose.yml"),
                Kind::StagingGuard => {
                    *p == dir.join(".hack-staging/.gitignore")
                        || self.declared() && *p == root.join(".hack-staging/.gitignore")
                }
                Kind::Ignore => {
                    *p == dir.join(".gitignore") || self.declared() && *p == root.join(".gitignore")
                }
                Kind::Layer | Kind::LocalLayer => {
                    journal::edit_path(dir, p) && p.extension().is_some_and(|ext| ext == "yaml")
                }
            };

            if !dest || !targets.insert(p) {
                return Err(refuse());
            }
        }
        let mut seen = BTreeSet::new();
        for state in &self.sources {
            if !allowed.contains(&state.path) || !seen.insert(&state.path) {
                return Err(refuse());
            }
        }
        if self.project.project_dir != *dir
            || self.project.project_root != ctx.project.project_root
            || !self.removable.iter().all(|p| removable.contains(p))
            || self.writes.iter().any(|w| {
                !self.sources.contains(&w.before)
                    && !(w.kind == Kind::Compose
                        && self
                            .compose_repair_sources
                            .as_ref()
                            .is_some_and(|list| list.contains(&w.before)))
            })
        {
            return Err(refuse());
        }
        Ok(())
    }
    pub(super) fn current(&self, lock: &Lock) -> Outcome<()> {
        lock.check()?;
        if journal::read(&lock.ctx.journal_path, &lock.ctx.project.project_root)?.as_ref()
            != Some(self)
        {
            return Err(refuse());
        }
        Ok(())
    }

    pub(super) fn save(&mut self, lock: &Lock, change: impl FnOnce(&mut Self)) -> Outcome<()> {
        self.current(lock)?;
        let mut next = self.clone();
        change(&mut next);
        storage::metadata(
            lock.slot,
            c"journal.json",
            Some(self),
            &next,
            storage::LIMIT,
        )?;
        *self = next;
        Ok(())
    }

    pub(super) fn changed(&self, path: &Path) -> Outcome<Failure> {
        let path = serde_json::to_string(path).map_err(|_| refuse())?;
        let manifest = serde_json::to_string(&self.manifest_path).map_err(|_| refuse())?;
        Ok(Failure::Message(format!(
            "Env migration input changed: {path}. Keep the legacy files and snapshot. To restore originals while retaining later edits privately, use hack env migrate --rollback-manifest {manifest} --preserve-changes (values omitted)."
        )))
    }
    pub(super) fn sources_match(&self, lock: &Lock) -> Outcome<()> {
        self.current(lock)?;
        let dir = &self.project.project_dir;
        let (names, overlays) = dotenv::filenames(dir)?;
        if (if self.declared() {
            contract::overlays(dir, None)?
                .iter()
                .any(|n| !self.overlay_names.contains(n))
                || (!inputs::absent(&dir.join("hack.toml"))
                    && !self
                        .sources
                        .iter()
                        .any(|s| s.path == dir.join("hack.toml") && s.sha256.is_some()))
        } else {
            overlays != self.overlay_names || !inputs::absent(&dir.join("hack.toml"))
        }) || names.iter().any(|s| {
            (s.starts_with("hack.env.") || s == ".env.state.json")
                && !self.sources.iter().any(|input| input.path == dir.join(s))
        }) {
            return Err(refuse());
        }
        for source in &self.sources {
            let current = FileState::read(&source.path)?;
            if let Some(revised) = self
                .compose_repair_sources
                .as_ref()
                .and_then(|list| list.iter().find(|s| s.path == source.path))
            {
                let compose = self.writes.last().ok_or_else(refuse)?;
                if (compose.after.path == source.path && current == compose.after)
                    || (current == *revised && (compose.after.path != source.path || !compose.done))
                {
                    continue;
                }
                return Err(self.changed(&source.path)?);
            }
            if let Some(edit) = self.edit(&source.path) {
                if current == edit.after || !edit.committed && current == edit.before {
                    continue;
                }
                return Err(refuse());
            }
            let good = match self.writes.iter().find(|w| w.after.path == source.path) {
                Some(w) => current == w.after || (!w.done && current == *source),
                None => current == *source,
            };
            if !good {
                return Err(self.changed(&source.path)?);
            }
        }
        Ok(())
    }
}

pub(super) fn start(
    lock: &Lock,
    plan: &Plan,
    prior: Option<&Journal>,
    validate: impl Fn() -> Outcome<()>,
) -> Outcome<(Journal, Snapshot)> {
    lock.check()?;
    let ctx = lock.ctx;
    validate()?;
    let mut sources: Vec<_> = plan
        .sources
        .values()
        .filter(|s| !plan.extra_edits.contains(&s.path))
        .cloned()
        .collect();
    sources.sort_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));
    sources.extend(
        plan.extra_edits
            .iter()
            .map(|path| plan.sources[path].clone()),
    );
    let snapshot = Snapshot::capture(lock, &sources)?;
    let writes = payloads::stage(lock, plan)?;
    let j = Journal {
        version: 1,
        kind: "hack-env-migration".to_owned(),
        project: ctx.project.clone(),
        manifest_path: snapshot.path(),
        state: State::Applying,
        sources,
        writes,
        removable: plan.removable.clone(),
        overlay_names: plan.overlay_names.clone(),
        removed: vec![],
        compose_repair: Some(
            if plan.deferred {
                "deferred"
            } else {
                "complete"
            }
            .to_owned(),
        ),
        validated: None,
        compose_repair_sources: None,
        store: plan.store.clone(),
        config_edits: None,
    };
    j.scope(ctx)?;
    validate()?;
    lock.check()?;
    storage::metadata(lock.slot, c"journal.json", prior, &j, storage::LIMIT)?;
    Ok((j, snapshot))
}

fn check_git(ctx: &Context, w: &Publication, consent: bool) -> Outcome<()> {
    if matches!(w.kind, Kind::LocalLayer | Kind::Key) {
        let root = &ctx.project.project_root;
        if ctx.tracked(&w.after.path)
            || (worktree::repository(root, ctx.signal)
                .ok_or_else(refuse)?
                .is_some()
                && !worktree::ignored(root, &w.after.path, ctx.signal).ok_or_else(refuse)?)
        {
            return Err(refuse());
        }
    } else if !consent && ctx.tracked(&w.after.path) {
        return Err(Failure::Closed(CONSENT));
    }
    Ok(())
}

fn publish(lock: &Lock, j: &Journal, w: &Publication, consent: bool) -> Outcome<()> {
    j.sources_match(lock)?;
    let path = &w.after.path;
    let name = component(path)?;
    let base = if w.kind == Kind::StagingGuard {
        path.parent().and_then(Path::parent)
    } else {
        path.parent()
    }
    .ok_or_else(refuse)?;
    let outer;
    let parent = if base == lock.project.path() {
        lock.project
    } else if base == lock.ctx.project.project_root
        && j.declared()
        && ((w.kind == Kind::Ignore && name.as_c_str() == c".gitignore")
            || (w.kind == Kind::Key
                && name.as_c_str() == c".hack.secret.key"
                && w.before.sha256.is_none()
                && w.after.mode == Some(0o600))
            || (w.kind == Kind::StagingGuard && name.as_c_str() == c".gitignore"))
    {
        outer = Directory::hold(base, false).ok_or_else(refuse)?;
        &outer
    } else {
        return Err(refuse());
    };
    if w.kind == Kind::StagingGuard {
        let dir = parent.private_child(".hack-staging").ok_or_else(refuse)?;
        if path != &dir.path().join(".gitignore") {
            return Err(refuse());
        }
        if FileState::read(path)? == w.after {
            return Ok(());
        }
        let contents = payloads::read(lock, w)?;
        if contents.as_slice() != b"*\n" {
            return Err(refuse());
        }
        dir.publish_secret(&name, &contents, true, || {
            j.sources_match(lock)
                .and_then(|()| check_git(lock.ctx, w, consent))
                .map_err(|_| invalid())
        })
        .and_then(|()| dir.sync())
        .map_err(|_| refuse())?;
    } else {
        if path.parent() != Some(parent.path()) {
            return Err(refuse());
        }
        lock.project
            .ensure_child(c".internal")
            .map_err(|_| refuse())?;
        let internal =
            Directory::hold(&lock.project.path().join(".internal"), false).ok_or_else(refuse)?;
        let key = CString::new(format!("{}.lock", name.to_str().map_err(|_| refuse())?))
            .map_err(|_| refuse())?;
        let guard =
            wait::acquire(&internal, &key, lock.ctx.signal, storage::WAIT).map_err(|_| refuse())?;
        let check = || {
            internal
                .check()
                .and_then(|()| guard.owns())
                .ok_or_else(refuse)?;
            j.sources_match(lock)?;
            check_git(lock.ctx, w, consent)?;
            lock.check()
        };
        check()?;
        let current = FileState::read(path)?;
        if current == w.after {
            return Ok(());
        }
        let prior = inputs::Prior::read(path).ok_or_else(refuse)?;
        if current != w.before || prior.readonly() {
            return Err(refuse());
        }
        let contents = payloads::read(lock, w)?;
        parent
            .publish_prepared(
                &name,
                &contents,
                w.after.mode.ok_or_else(refuse)?,
                prior.perms(),
                || {
                    check().map_err(|_| invalid())?;
                    if inputs::Prior::read(path).as_ref() != Some(&prior)
                        || FileState::read(path).ok().as_ref() != Some(&w.before)
                    {
                        return Err(invalid());
                    }
                    lock.check().map_err(|_| invalid())
                },
            )
            .and_then(|()| parent.sync())
            .map_err(|_| refuse())?;
        check()?
    }
    if FileState::read(path)? != w.after {
        return Err(refuse());
    }
    Ok(())
}

pub(super) fn finish(
    lock: &Lock,
    j: &mut Journal,
    snapshot: &mut Snapshot,
    consent: bool,
) -> Outcome<()> {
    j.sources_match(lock)?;
    for index in 0..j.writes.len() {
        let w = &j.writes[index];
        if w.done {
            continue;
        }
        publish(lock, j, w, consent)?;
        snapshot.record(&w.after)?;
        j.save(lock, |current| current.writes[index].done = true)?;
    }
    j.sources_match(lock)?;
    for item in &j.writes {
        if matches!(item.kind, Kind::LocalLayer | Kind::Key) {
            check_git(lock.ctx, item, consent)?
        }
    }
    // Reopen the written layers through the same decoder used for edits.
    for name in std::iter::once("default").chain(j.overlay_names.iter().map(String::as_str)) {
        let path = lock.project.path().join(format!("hack.env.{name}.yaml"));
        // A legacy overlay identical to the base contributes no layer.
        if name != "default"
            && !j.writes.iter().any(|w| w.after.path == path)
            && inputs::absent(&path)
        {
            continue;
        }
        if j.declared() && !j.writes.iter().any(|w| w.after.path == path) {
            let overlay = (name != "default").then_some(name);
            let (mut resolved, _) =
                layers::Layers::load(&j.project.project_root, None, overlay, lock.ctx.signal)
                    .ok_or_else(refuse)?;
            if resolved.files().is_empty() {
                return Err(refuse());
            }
            resolved
                .unlock(
                    &j.project.project_root,
                    j.project.service_names.iter().map(String::as_str),
                    false,
                    lock.ctx.signal,
                )
                .ok_or_else(refuse)?;
        } else {
            let text = inputs::document(&path).flatten().ok_or_else(refuse)?;
            yaml::Document::read(name, Some(&text)).ok_or_else(refuse)?;
        }
    }
    j.sources_match(lock)?;
    j.save(lock, |current| {
        current.state = State::Complete;
        if current.compose_repair.as_deref() == Some("applying") {
            current.compose_repair = Some("complete".into())
        }
    })
}

pub(super) fn apply(
    ctx: &Context,
    cmd: &Invocation,
    prior: Option<&Journal>,
) -> Outcome<io::Result<ExitCode>> {
    storage::outside(ctx, &ctx.journal_path)?;
    let consent = cmd.flag("accept-tracked-env-changes");
    let machine = cmd.flag("json");
    let active = prior.filter(|j| j.state != State::RolledBack);
    let path = &ctx.journal_path;
    let plan = if let Some(j) = active {
        if matches!(j.state, State::RollingBack | State::Cleaning) {
            return Err(Failure::Message(format!(
                "Env migration needs recovery. Resume hack env migrate --rollback-manifest {} before applying again; no migration files were changed.",
                serde_json::to_string(&j.manifest_path).map_err(|_| refuse())?
            )));
        }
        if repair::pending(j) {
            let pending = repair::prepare(ctx, j)?;
            if !consent && pending.writes.iter().any(|w| ctx.tracked(&w.before.path)) {
                return Err(Failure::Closed(CONSENT));
            }
        }
        j.scope(ctx)?;
        if !consent
            && j.writes
                .iter()
                .any(|w| !w.done && ctx.tracked(&w.after.path))
        {
            return Err(Failure::Closed(CONSENT));
        }
        None
    } else {
        let plan = Plan::prepare(ctx, true)?;
        if !consent && plan.writes.iter().any(|w| ctx.tracked(&w.before.path)) {
            return Err(Failure::Closed(CONSENT));
        }
        if plan.writes.is_empty() && plan.removable.is_empty() {
            return Ok(emit(
                machine,
                Complete {
                    status: "already_complete",
                    journal_path: path,
                    manifest_path: None,
                    payload_cleanup: None,
                },
            ));
        }
        Some(plan)
    };
    storage::locked(ctx, |lock| {
        let current = journal::read(path, &ctx.project.project_root)?;
        if current.as_ref() != prior {
            return Err(Failure::Closed(
                "Env migration state changed while waiting. Repeat the preview and apply command; no project files were changed.",
            ));
        }
        let (mut j, mut snapshot) = if let Some(plan) = plan {
            start(lock, &plan, prior, || plan.recheck(ctx, true))?
        } else {
            let mut j = current.ok_or_else(refuse)?;
            if repair::pending(&j) {
                repair::extend(lock, &mut j, consent)?;
            }
            if matches!(j.state, State::Complete | State::Cleaned) {
                return Ok(emit(
                    machine,
                    Complete {
                        status: "already_complete",
                        journal_path: path,
                        manifest_path: Some(&j.manifest_path),
                        payload_cleanup: Some(payloads::purge(lock)),
                    },
                ));
            }
            if j.state != State::Applying
                || (j.project != ctx.project && j.compose_repair_sources.is_none())
            {
                return Err(refuse());
            }
            j.sources_match(lock)?;
            let snapshot = Snapshot::load(lock, &j)?;
            if j.compose_repair_sources.is_some() {
                repair::recover(lock, &j, &snapshot)?
            } else {
                Plan::recover(lock, &j, &snapshot)?;
            }
            (j, snapshot)
        };
        finish(lock, &mut j, &mut snapshot, consent)?;
        let payload_cleanup = payloads::purge(lock);
        Ok(emit(
            machine,
            Applied {
                payload_cleanup,
                status: "applied",
                journal_path: path,
                manifest_path: &j.manifest_path,
            },
        ))
    })
}
