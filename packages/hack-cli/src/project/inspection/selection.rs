//! Legacy discovery prefers a primary directory over a nearer .dev, but
//! must never cross a native boundary. A registered name binds one root.
use super::{
    Failure::{self, Defer, Target},
    Read, Request,
};
use crate::{
    inputs::{absent, document},
    project::{self, Project, registry},
    settings,
};
use serde_json::Value;
use std::{
    io,
    path::{Path, PathBuf},
};

pub(in crate::project) struct Selected {
    pub project: Project,
    pub registry: Value,
}

fn missing(request: &Request, reason: &'static str) -> Failure {
    if !request.checkout_only() {
        return Target(reason);
    }
    let Some(name) = request.name.as_deref() else {
        return Failure::Missing;
    };
    let typed = request.cmd.value("project").map(settings::trim);
    if typed == Some(name) {
        return Failure::Usage(project::UNKNOWN.replacen(
            "project.",
            &format!("project \"{name}\"."),
            1,
        ));
    }
    Failure::Usage(project::UNKNOWN.to_owned())
}

fn directory(root: &Path, request: &Request, reason: &'static str) -> Read<()> {
    match root.metadata() {
        Ok(m) if m.is_dir() => {
            if !request.catalog() && root.canonicalize().ok().as_deref() != Some(root) {
                return Err(Defer);
            }
            Ok(())
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(Defer),
        _ if request.checkout_only() && request.name.is_none() => Err(Defer),
        _ => Err(missing(request, reason)),
    }
}

fn named(request: &Request, data: &Value, name: &str) -> Read<(PathBuf, String)> {
    let mut rows =
        registry::entries(data).filter(|(_, n)| project::slug(n).as_deref() == Some(name));
    let Some((row, _)) = rows.next() else {
        return Err(missing(request, "project_not_found"));
    };
    if rows.next().is_some()
        || registry::entries(data)
            .filter(|(r, _)| r["id"] == row["id"])
            .count()
            != 1
    {
        return Err(if request.checkout_only() {
            Defer
        } else {
            Target("ambiguous_project")
        });
    }
    let root = Path::new(row["repoRoot"].as_str().ok_or(Defer)?);
    if !root.is_absolute() {
        return Err(Defer);
    }
    let root = settings::absolute(root).ok_or(Defer)?;
    directory(&root, request, "registered_root_missing")?;
    Ok((
        root,
        row["projectDirName"].as_str().ok_or(Defer)?.to_owned(),
    ))
}

fn native(root: &Path, catalog: bool) -> Read<bool> {
    let dir = root.join(".hack");
    if !absent(&dir.join(".internal/legacy-compose-adoption-v1")) {
        return Err(Defer);
    }
    if !absent(&dir.join("hack.project.json")) {
        return Ok(true);
    }
    // A checkout alias is resolved above the project directory. Never
    // follow a redirected .hack to read its config or edit its Compose file.
    if catalog
        && dir.symlink_metadata().is_ok_and(|m| m.is_symlink())
        && !absent(&dir.join("docker-compose.yml"))
    {
        return Err(Failure::UnsafeCompose);
    }
    let path = dir.join("hack.config.json");
    if absent(&path) {
        return Ok(false);
    }
    if path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() > hack_config_compiler::MAX_INPUT_BYTES as u64)
    {
        // Native marker discovery is bounded separately from the 4 MiB
        // configuration generation limit.
        return if catalog { Err(Defer) } else { Ok(false) };
    }
    let text = document(&path).ok_or(Defer)?.ok_or(Defer)?;
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => Ok(value.get("schema_version").is_some()),
        Err(_) => Err(Defer),
    }
}

fn legacy(root: &Path, name: &str, catalog: bool) -> Read<Option<Project>> {
    let dir = root.join(name);
    let compose = dir.join("docker-compose.yml");
    if absent(&compose) {
        return Ok(None);
    }
    if catalog
        && (!compose.symlink_metadata().is_ok_and(|m| m.is_file())
            || dir.canonicalize().as_ref().ok() != Some(&dir))
    {
        return Err(Failure::UnsafeCompose);
    }
    if !compose.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(Defer);
    }
    Project::exact(root, &dir).map(Some).ok_or(Defer)
}

fn discover(request: &Request, data: &Value) -> Read<Project> {
    let unsupported = |root: &Path| {
        if request.checkout_only() {
            // native() established an authored marker. Check for any coexisting inputs.
            return crate::inputs::format_at(root, true)
                .map(Failure::Authored)
                .unwrap_or(Defer);
        }
        Target("project_inputs_unsupported")
    };
    let no_project = || missing(request, "no_project_context");
    if let Some(name) = &request.name {
        let (root, dir) = named(request, data, name)?;
        let root = if request.catalog() {
            root.canonicalize().map_err(|_| Defer)?
        } else {
            root
        };
        if native(&root, request.catalog())? {
            return Err(unsupported(&root));
        }
        return legacy(&root, &dir, request.catalog())?.ok_or_else(no_project);
    }
    let path = request.cmd.value("path").unwrap_or(".");
    let start = settings::absolute(Path::new(path)).ok_or(Defer)?;
    // Owner display searches from an optional path, even when its leaf
    // has yet to be created. The target contract requires an existing path.
    let start = if request.checkout_only() {
        start.ancestors().find(|p| !absent(p)).ok_or(Defer)?
    } else {
        start.as_path()
    };
    directory(start, request, "path_not_found")?;
    legacy_from(start, Some(request), |root| Err(unsupported(root)))?.ok_or_else(no_project)
}

fn legacy_from(
    start: &Path,
    request: Option<&Request>,
    on_native: impl FnOnce(&Path) -> Read<Option<Project>>,
) -> Read<Option<Project>> {
    let mut nearest = None;
    let catalog = request.is_some_and(Request::catalog);
    // Branch discovery also requires a regular, non-redirected Compose file.
    let strict = request.is_none() || catalog;
    for path in start.ancestors() {
        // Walk the caller's spelling, resolving one candidate at a time.
        // Following a link before walking parents can select another project.
        // Keep .hack and its file outside the resolved prefix. The editor
        // replays discovery and compares the binding under the physical lock.
        let physical = catalog
            .then(|| path.canonicalize())
            .transpose()
            .map_err(|_| Defer)?;
        let root = physical.as_deref().unwrap_or(path);
        if native(root, strict)? {
            return match nearest {
                Some(_) => Ok(nearest),
                None => on_native(root),
            };
        }
        if let Some(project) = legacy(root, ".hack", strict)? {
            return Ok(Some(project));
        }
        if nearest.is_none() {
            nearest = legacy(root, ".dev", strict)?;
        }
    }
    Ok(nearest)
}

impl Project {
    // Only a Compose checkout scopes an implicit projects --branch
    // filter. An authored boundary ends discovery without selecting a
    // project. A config-only directory (including HOME) does neither.
    pub(crate) fn branch_context() -> Option<Option<Self>> {
        legacy_from(&std::env::current_dir().ok()?, None, |_| Ok(None)).ok()
    }
}

impl Selected {
    pub fn read(request: &Request) -> Read<Self> {
        let registry = if request.checkout_only() && request.name.is_none() {
            Value::Null
        } else {
            registry::read(&request.registry).ok_or(Defer)?
        };
        let project = discover(request, &registry)?;
        Ok(Self { project, registry })
    }

    pub fn unchanged(&self, request: &Request) -> bool {
        self.project.unchanged()
            && Self::read(request).is_ok_and(|after| {
                after.registry == self.registry
                    && after.project.root == self.project.root
                    && after.project.dir == self.project.dir
                    && self.project.unchanged()
            })
    }
}

#[test]
fn catalog_edit_loses_ownership_after_a_checkout_link_moves() {
    use crate::{cli::CLI, saved::direct::tests::fixture};
    use std::{fs, os::unix::fs::symlink, sync::atomic::AtomicUsize};
    let (_first, first, parent) = fixture();
    let (_second, second, _) = fixture();
    let link = parent.join("selected");
    symlink(&first.root, &link).unwrap();
    let cmd = CLI
        .parse(&[
            "service".into(),
            "add".into(),
            "redis".into(),
            "--path".into(),
            link.clone().into_os_string(),
        ])
        .unwrap();
    let request = Request {
        cmd: &cmd,
        signal: &AtomicUsize::new(0),
        name: None,
        registry: parent.join("projects.json"),
    };
    let selected = Selected::read(&request).ok().unwrap();
    assert_eq!(selected.project.root, first.root);
    assert!(selected.unchanged(&request));
    symlink(&second.root, parent.join("replacement")).unwrap();
    fs::rename(parent.join("replacement"), link).unwrap();
    assert_eq!(
        Selected::read(&request).ok().unwrap().project.root,
        second.root
    );
    assert!(!selected.unchanged(&request));
}
