//! A clean down removes the launch entry, but retains generated inputs.
//! Verify the selected instance's identity. A branch may also see the
//! main copy's shared inputs, which need a separate check under its name.
//! A filename or an empty state file alone proves no ownership.
use super::{Evidence, Selection};
use crate::{
    compose::{foreground::internal_store, run},
    inputs::absent,
    saved::{Directory, Record},
};
use hack_config_compiler::MAX_INPUT_BYTES;
use std::{env, fs, path::Path};

fn private(path: &Path) -> Option<Record> {
    let parent = Directory::hold(path.parent()?, false)?;
    let record = Record::read(path, MAX_INPUT_BYTES)?;
    parent.check()?;
    Some(record)
}

fn matches(path: &Path, expected: &str) -> Option<()> {
    let file = private(path)?;
    (file.contents() == expected.as_bytes()).then_some(())?;
    file.unchanged()
}

pub(super) fn observe(s: &Selection, name: &str) -> Option<Evidence> {
    for key in ["COMPOSE_FILE", "COMPOSE_ENV_FILES"] {
        if env::var_os(key).is_some_and(|v| !v.is_empty())
            || s.globals.get(key).is_some_and(|v| !v.is_empty())
        {
            return None;
        }
    }
    let dir = &s.project.dir;
    let branch = s.instance.branch.as_deref();
    let common = dir.join(".internal");
    let main = common.join("compose.runtime.override.yml");
    let runtime = match branch {
        Some(slug) => dir
            .join(".branch")
            .join(format!("compose.{slug}.runtime.override.yml")),
        None => main.clone(),
    };
    let environment = common.join("compose.env.override.yml");
    let internal = internal_store(dir, branch)?;
    for path in [dir, &common] {
        if absent(path) {
            continue;
        }
        if !path.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        for entry in fs::read_dir(path).ok()? {
            let entry = entry.ok()?;
            let file = entry.file_name().into_string().ok()?.to_ascii_lowercase();
            if (file.starts_with("compose.") || file.starts_with("docker-compose."))
                && (file.ends_with(".override.yml") || file.ends_with(".override.yaml"))
                && entry.path() != main
                && entry.path() != environment
            {
                return None;
            }
        }
    }
    let labels = branch.map(|slug| {
        dir.join(".branch")
            .join(format!("compose.{slug}.override.yml"))
    });
    if let Some(path) = &labels {
        let parent = path.parent()?;
        if !absent(parent) {
            Directory::hold(parent, false)?;
        }
    }
    let sibling = branch.is_some() && !absent(&main);
    if sibling {
        let metadata = run::metadata::main_runtime(s)?;
        if !metadata.contains("\n      HACK_RUNTIME_METADATA: ") {
            return None;
        }
        matches(&main, &metadata)?;
    }
    let has_env = !absent(&environment);
    if has_env {
        let file = private(&environment)?;
        run::reference_input(s, file.contents())?;
        file.unchanged()?;
    }
    if absent(&runtime) {
        (absent(&internal) && labels.as_deref().is_none_or(absent)).then_some(())?;
        return if sibling {
            Some(Evidence::Generated)
        } else {
            (!has_env).then_some(Evidence::Empty)
        };
    }

    let expected = run::metadata::render(s, name)?;
    if !expected.runtime.contains("\n      HACK_RUNTIME_METADATA: ") {
        return None;
    }
    matches(&runtime, &expected.runtime)?;
    if let Some(path) = labels {
        match expected.labels {
            Some(content) => matches(&path, &content)?,
            None if !absent(&path) => return None,
            None => {}
        }
    }
    if !absent(&internal) {
        matches(&internal, &run::recorded_internal(s)?)?;
    }
    Some(Evidence::Generated)
}
