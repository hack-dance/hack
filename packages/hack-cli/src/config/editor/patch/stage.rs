//! Rebase editor operations onto the files a legacy migration would
//! produce, without mutating a checkout during validation.
use super::*;
use environment::migration::implicit;

// Only object keys changed by migration may modify an authored draft.
// Edits to sibling properties survive. Arrays are atomic.
fn merge(
    original: Option<&Yaml>,
    draft: Option<&Yaml>,
    upgraded: Option<&Yaml>,
) -> Result<Option<Yaml>, ()> {
    if original == upgraded || draft == upgraded {
        return Ok(draft.cloned());
    }
    if original == draft {
        return Ok(upgraded.cloned());
    }
    let (Some(Yaml::Mapping(old)), Some(Yaml::Mapping(current)), Some(Yaml::Mapping(next))) =
        (original, draft, upgraded)
    else {
        return Err(());
    };
    let mut result = current.clone();
    for key in old
        .keys()
        .chain(next.keys().filter(|k| !old.contains_key(*k)))
    {
        match merge(old.get(key), current.get(key), next.get(key))? {
            Some(value) => {
                result.insert(key.to_owned(), value);
            }
            None => {
                result.shift_remove(key);
            }
        }
    }
    Ok(Some(Yaml::Mapping(result)))
}

fn rebuild(original: &str, draft: &str, upgraded: &str) -> Option<Zeroizing<String>> {
    let parse = |s: &str| serde_json::from_str::<Yaml>(s).ok();
    let merged = merge(
        Some(&parse(original)?),
        Some(&parse(draft)?),
        Some(&parse(upgraded)?),
    )
    .ok()??;
    let mut text = serde_json::to_string_pretty(&merged).ok()?;
    if draft.ends_with('\n') {
        text.push('\n')
    }
    Some(Zeroizing::new(text))
}

fn needs_ignore(
    saved: &Snapshot,
    next: &Snapshot,
    plan: &Assessment<'_>,
    signal: &AtomicUsize,
) -> Option<bool> {
    for file in plan
        .files
        .values()
        .filter(|f| f.layer.owner == "local" && !f.env.is_empty())
    {
        if file.env.iter().any(|change| change.value.is_some())
            || next.primary.is_some()
                && !worktree::ignored(&saved.project.root, &file.layer.file, signal)?
        {
            return Some(true);
        }
    }
    Some(false)
}

pub(super) fn stage(
    plan: &mut Assessment<'_>,
    saved: &Snapshot,
    next: &Snapshot,
    patch: &Patch,
    cmd: &Invocation,
    signal: &AtomicUsize,
) -> Option<bool> {
    let Some(file) = plan.files.values().find(|f| !f.env.is_empty()) else {
        return Some(true);
    };
    let dir = &saved.project.dir;
    if batch::modern(dir, next.primary.as_deref())? || inputs::absent(&dir.join("hack.env.json")) {
        return Some(true);
    }
    if !plan.issues.is_empty() {
        return Some(true);
    }
    let hidden = protected_overlays(&Snapshot::project_value(&saved.layers[0])?);
    let migration = match implicit::preview(
        &saved.project,
        signal,
        needs_ignore(saved, next, plan, signal)?,
        &hidden,
        plan.files
            .values()
            .map(|item| (item.layer.file.as_path(), item.layer.contents())),
        cmd.path == "config apply",
    )? {
        Ok(result) => result,
        Err(message) => {
            plan.issues
                .push(invalid(&file.layer.id, &[], None, &message));
            return Some(false);
        }
    };
    for item in plan.files.values_mut() {
        let Some(baseline) = migration.output(&item.layer.file) else {
            continue;
        };
        item.baseline = Some(Zeroizing::new(baseline.into()));
        if item.source {
            item.text = rebuild(item.layer.contents()?, item.text.as_deref()?, baseline);
            if item.text.is_none() {
                plan.issues.push(invalid(
                    &item.layer.id,
                    &[],
                    None,
                    "This Source edit and the env migration change the same setting.",
                ));
            }
        } else {
            item.text = item.baseline.clone();
            for change in &patch.changes {
                if change.layer == item.layer.id
                    && matches!(change.edit, Edit::Project { .. })
                    && let Err(issue) = item.edit(&change.edit)?
                {
                    plan.issues.push(issue);
                }
            }
        }
    }

    plan.migration = Some(migration);
    Some(true)
}
