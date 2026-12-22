//! Bind every mutation to the registered checkout, the held run
//! and a verified original. A saved journal never selects an arbitrary
//! chmod or removal path, even if it names a second snapshotted file.
mod agents;
mod ignore;
mod keys;
use super::{Fix, Request, State, Target, agent, journal::Session, process, settings};
use crate::{
    saved::Directory,
    upgrade::{
        manifest::{Entry, Image},
        registry, snapshot,
    },
};
use std::{ffi::CString, fs, path::Path};

const CONFLICT: &str = "Not changed: target identity or recoverable snapshot coverage could not be verified; inspect the target and snapshot before retrying.";

fn original<'a>(run: &'a Session<'_>, path: &Path) -> Option<&'a Entry> {
    run.valid()?;
    let entry = run
        .snapshot
        .manifest
        .entries
        .iter()
        .find(|e| e.path == path)?;
    if entry.before != Image::Absent {
        run.snapshot.blob(&entry.before)?;
    }
    Some(entry)
}

fn state(path: &Path) -> Option<Image> {
    Some(snapshot::inspect(path).ok()?.0)
}

fn parent(path: &Path) -> Option<Directory> {
    let dir = path.parent()?;
    let meta = dir.symlink_metadata().ok()?;
    if !meta.is_dir() {
        return None;
    }
    let real = dir.canonicalize().ok()?;
    let held = Directory::hold(&real, false)?;
    snapshot::same(&meta, &dir.metadata().ok()?).then_some(held)
}

fn selected(req: &Request<'_>, target: &Target) -> Option<()> {
    let Some(name) = &target.project else {
        return (target.root == req.home && target.fix == Fix::AgentIntegrations).then_some(());
    };
    let registry = settings::absolute(&settings::config_path()?)?.with_file_name("projects.json");
    let dir = target.dir.as_deref()?;
    let list = registry::inspect(&registry).ok()?;
    let row = list
        .registered
        .iter()
        .find(|c| &c.project == name && target.root == c.root && c.dir == dir)?;
    if dir.parent() != Some(row.root.as_path())
        || !matches!(row.classify(), registry::State::Live(_))
    {
        return None;
    }
    Some(())
}

fn name(path: &Path) -> Option<CString> {
    CString::new(path.file_name()?.as_encoded_bytes()).ok()
}

fn available(run: &Session<'_>, dir: &Directory, path: &Path) -> Option<()> {
    run.valid()?;
    dir.check()?;
    (path.parent()?.canonicalize().ok()? == dir.path()).then_some(())
}

fn failed(target: &mut Target, message: &str) {
    target.outcome(State::Failed, Some(message.to_owned()))
}

fn not_recorded(req: &Request<'_>) -> String {
    format!(
        "Changed, but the snapshot could not record what was written; {} upgrade rollback needs --overwrite for this file.",
        req.cli.prefix
    )
}

pub(super) fn apply(
    req: &Request<'_>,
    run: &mut Session<'_>,
    mut target: Target,
    resume: bool,
) -> Target {
    let ok = selected(req, &target).and_then(|()| match target.fix {
        Fix::IgnoreRules => ignore::apply(req, run, &mut target, resume),
        Fix::EnvKeyPermissions => keys::apply(run, &mut target, resume),
        Fix::AgentIntegrations => agents::apply(req, run, &mut target),
    });
    if ok.is_none() {
        target.outcome(State::Refused, Some(CONFLICT.into()))
    }
    target
}
