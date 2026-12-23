//! Branch commands can encounter two checkouts with the same configured
//! name. A name alone cannot redirect a registration or prove a Git link.
use super::{Edit, Project, output, registry};
use crate::worktree;
use serde_json::{Value, json};
use std::{path::Path, sync::atomic::AtomicUsize};

pub(super) fn other_checkout(
    edit: &mut Edit<'_>,
    project: &Project,
    name: &str,
    still_selected: impl FnOnce() -> bool,
) -> Option<()> {
    let row = super::super::named::find(&edit.data, name).ok()?;
    let id = row["id"].as_str()?;
    let index = edit.data["projects"]
        .as_array()?
        .iter()
        .position(|value| std::ptr::eq(value, row))?;
    let root = Path::new(row["repoRoot"].as_str()?).to_owned();
    let dir = Path::new(row["projectDir"].as_str()?).to_owned();
    let incoming = project.dir.to_str()?;
    let destination = project.root.to_str()?;
    let registered = root.to_str()?;
    if !root.is_absolute()
        || dir != root.join(row["projectDirName"].as_str()?)
        || registered
            .chars()
            .chain(incoming.chars())
            .any(char::is_control)
        || root.canonicalize().ok()? != root
    {
        return None;
    }
    let signal = AtomicUsize::new(0);
    let current = worktree::repository(&project.root, &signal)?;
    let other = worktree::repository(&root, &signal)?;
    let Some((current, other)) = current.zip(other).filter(|(a, b)| a.common() == b.common())
    else {
        output::diagnostic(&format!(
            "WARN: Project name conflict: \"{name}\" is already registered at {registered}\nIncoming project dir: {incoming}\nTip: rename one project (hack.config.json name) to keep names unique."
        ));
        return None;
    };

    // Only exact repository roots with two verified working directories
    // qualify. A nested project or a moved primary needs its own resolver.
    if current.root != project.root
        || other.root != root
        || root == project.root
        || dir.canonicalize().ok()? != dir
        || registry::entries(&edit.data).any(|(entry, _)| {
            entry["projectDir"] == incoming
                || (entry["id"] != id
                    && entry["worktrees"]
                        .as_array()
                        .is_some_and(|rows| rows.iter().any(|r| r["path"] == destination)))
        })
    {
        return None;
    }
    // A detached HEAD has no current branch. A failed Git invocation
    // cannot establish detachment and must not overwrite an existing entry.
    let read_branch = || {
        worktree::observe(&project.root, false, &signal).map(|observation| observation.git_branch)
    };
    let branch = read_branch()?;
    let entry = edit.data["projects"].as_array_mut()?.get_mut(index)?;
    remember(entry, destination, branch.as_deref())?;
    edit.publish(|| {
        still_selected()
            && dir.canonicalize().ok().as_ref() == Some(&dir)
            && current.unchanged(&signal)
            && other.unchanged(&signal)
            && read_branch() == Some(branch)
    })
    .ok()
}

/// Called only after the owner proves both roots belong to this repository.
pub(crate) fn remember(entry: &mut Value, destination: &str, branch: Option<&str>) -> Option<()> {
    let items = entry
        .as_object_mut()?
        .entry("worktrees")
        .or_insert_with(|| json!([]))
        .as_array_mut()?;
    let mut selected = None;
    for (i, item) in items.iter().enumerate() {
        if item["path"].as_str()? == destination && selected.replace(i).is_some() {
            return None;
        }
    }
    let index = selected.unwrap_or_else(|| {
        items.push(json!({"path": destination}));
        items.len() - 1
    });
    items[index]["branch"] = json!(branch);
    items[index]["lastSeenAt"] = Value::String(output::now());
    items.sort_by(|a, b| {
        output::locale_cmp(
            a["path"].as_str().unwrap_or_default(),
            b["path"].as_str().unwrap_or_default(),
        )
    });
    Some(())
}
