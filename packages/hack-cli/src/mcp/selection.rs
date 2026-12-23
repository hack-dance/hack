//! Preserve the selection rules for each MCP operation. In particular
//! instances requires registration while init accepts an unregistered path.
use super::Session;
use crate::{
    config::legacy::{self, Family},
    inputs::{self, Format},
    project::{self, registry},
    settings,
};
use serde_json::Value;
use std::{env, path::Path};

const IO: &str = "project_inspection_failed";
const AMBIGUOUS: &str = "ambiguous_project";
const CONFLICT: &str = "project_input_conflict";
const MISSING: &str = "project_not_found";

type Selection<T> = Result<T, &'static str>;

fn named<'a>(rows: &'a Value, name: &str) -> Selection<&'a Value> {
    let mut matches = registry::entries(rows)
        .filter(|(_, candidate)| project::slug(candidate).as_deref() == Some(name));
    let (row, _) = matches.next().ok_or(MISSING)?;
    if matches.next().is_some()
        || registry::entries(rows)
            .filter(|(r, _)| r["id"] == row["id"])
            .nth(1)
            .is_some()
    {
        return Err(AMBIGUOUS);
    }
    Ok(row)
}

fn verify(row: &Value) -> Selection<&Path> {
    let root = Path::new(row["repoRoot"].as_str().ok_or(IO)?);
    if !root.is_absolute() {
        return Err(IO);
    }
    match legacy::inspect_root(root).ok_or(IO)? {
        Format::Conflict => Err(CONFLICT),
        Format::Native => Ok(root),
        Format::Legacy => {
            let dir = root.join(row["projectDirName"].as_str().ok_or(IO)?);
            if inputs::present(&dir.join("docker-compose.yml")).ok_or(IO)? {
                Ok(root)
            } else {
                Err(MISSING)
            }
        }
    }
}

fn containing(rows: &Value, path: &Path, instances: bool) -> Selection<Option<String>> {
    let mut depth = 0;
    let mut best = None;
    let mut ambiguous = false;
    for (row, name) in registry::entries(rows) {
        for field in ["repoRoot", "projectDir"] {
            let root = settings::absolute(Path::new(row[field].as_str().ok_or(IO)?)).ok_or(IO)?;
            if !path.starts_with(&root) {
                continue;
            }
            if !instances {
                return Ok(Some(name));
            }
            let n = root.as_os_str().len();
            if n > depth {
                depth = n;
                best = project::slug(&name);
                ambiguous = false;
            } else if n == depth && best != project::slug(&name) {
                ambiguous = true;
            }
        }
    }
    if ambiguous { Err(AMBIGUOUS) } else { Ok(best) }
}

/// The instances tool consumes the bare project slug. Other tools consume a
/// fused selector or no selector at all when discovery owns the current root.
pub(super) fn resolve(session: &Session, tool: &str, args: &Value) -> Selection<Option<String>> {
    let init = tool == "init";
    let instances = tool == "instances";
    let path = args["repoRoot"]
        .as_str()
        .or_else(|| args["path"].as_str())
        .filter(|p| !p.is_empty());
    if init && path.is_none() {
        return Err("init_path_required");
    }
    if ["projectName", "repoRoot", "path"]
        .iter()
        .filter(|k| args.get(**k).is_some())
        .count()
        > 1
    {
        return Err("conflicting_project_selection");
    }
    let read = || registry::read(&session.registry).ok_or(IO);
    if let Some(name) = args["projectName"].as_str() {
        let slug = project::slug(name).ok_or("invalid_project_name")?;
        let rows = read()?;
        let row = named(&rows, &slug)?;
        if instances {
            return Ok(Some(slug));
        }
        let root = verify(row)?;
        return Ok(Some(if tool == "doctor" {
            format!("--path={}", root.display())
        } else {
            format!("--project={slug}")
        }));
    }
    let absolute = if let Some(value) = path {
        let resolved = settings::absolute(Path::new(value)).ok_or("path_not_found")?;
        if !resolved.exists() {
            return Err("path_not_found");
        }
        resolved
    } else {
        let cwd = env::current_dir().map_err(|_| IO)?;
        if !instances {
            match legacy::discover(&cwd).ok_or(IO)? {
                Family::Conflict => return Err(CONFLICT),
                Family::Absent => (),
                _ => return Ok(None),
            }
        }
        cwd
    };
    if !init {
        let name = containing(&read()?, &absolute, instances)?.ok_or(if path.is_some() {
            "path_not_registered"
        } else {
            "no_project_context"
        })?;
        if instances {
            return Ok(Some(name));
        }
    }
    Ok(Some(format!("--path={}", absolute.display())))
}
