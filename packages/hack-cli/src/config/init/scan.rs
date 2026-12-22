//! Discovery must see existing project boundaries even when the input
//! selection is nested below a package boundary.
use super::*;
use serde_yaml_ng::Value as Yaml;
use std::path::PathBuf;

#[derive(PartialEq)]
pub(crate) enum Existing {
    Native(&'static str),
    Conflict,
    Legacy,
    Empty,
}

pub(crate) fn inspect(dir: &Path) -> Option<Existing> {
    let hack = dir.join(".hack");
    let marked = if inputs::absent(&hack.join("hack.config.json")) {
        false
    } else {
        let doc = inputs::document(&hack.join("hack.config.json"))??;
        hack_config_compiler::read_document(doc.as_bytes())
            .ok()?
            .get("schema_version")
            .is_some()
    };
    match inputs::format_at(dir, marked)? {
        inputs::Format::Conflict => Some(Existing::Conflict),
        inputs::Format::Native => Some(Existing::Native(if marked {
            ".hack/hack.config.json"
        } else {
            ".hack/hack.project.json"
        })),
        inputs::Format::Legacy => {
            for folder in [hack, dir.join(".dev")] {
                for name in ["hack.config.json", "hack.toml", "docker-compose.yml"] {
                    if !inputs::absent(&folder.join(name)) {
                        return Some(Existing::Legacy);
                    }
                }
            }
            Some(Existing::Empty)
        }
    }
}

pub(crate) fn root(start: &Path) -> Option<PathBuf> {
    for dir in start.ancestors() {
        if !inputs::absent(&dir.join("package.json")) || !inputs::absent(&dir.join(".git")) {
            return Some(dir.to_path_buf());
        }
    }
    Some(start.to_path_buf())
}

fn present(v: &Yaml) -> bool {
    match v {
        Yaml::Null => false,
        Yaml::Sequence(s) => !s.is_empty(),
        Yaml::Mapping(m) => !m.is_empty(),
        _ => true,
    }
}

pub(super) const COMPOSE: [&str; 4] = [
    "docker-compose.yml",
    "docker-compose.yaml",
    "compose.yml",
    "compose.yaml",
];
#[derive(Default, PartialEq)]
pub(super) struct Scan {
    files: Vec<String>,
    pub warnings: Vec<String>,
    pub incompatible: Vec<String>,
}

impl Scan {
    pub fn read(root: &Path, native: bool) -> Option<Self> {
        let mut scan = Self::default();
        if !native {
            return Some(scan);
        }
        for name in COMPOSE {
            let path = root.join(name);
            let Some(text) = inputs::document(&path)? else {
                scan.files.push(String::new());
                continue;
            };
            let mut doc = serde_yaml_ng::from_str::<Yaml>(&text).ok();
            scan.files.push(format!("{name}\n{text}"));
            if !doc
                .as_mut()
                .is_some_and(|d| d.is_mapping() && d.apply_merge().is_ok())
            {
                scan.warnings.push(format!("{name} could not be read as a Compose file, so it was not checked for fields the native format cannot express (ports, env_file, build args)."));
                continue;
            }
            let Some(services) = doc.as_ref()?["services"].as_mapping() else {
                continue;
            };
            let mut fields = vec![];
            for (service, opts) in services {
                let service = service.as_str()?;
                if service.chars().any(char::is_control) {
                    return None;
                }
                for (k, v) in [
                    ("ports", &opts["ports"]),
                    ("env_file", &opts["env_file"]),
                    ("build.args", &opts["build"]["args"]),
                ] {
                    if present(v) {
                        fields.push(format!("services.{service}.{k}"))
                    }
                }
            }
            if !fields.is_empty() {
                scan.incompatible
                    .push(format!("{name}: {}", fields.join(", ")));
            }
        }
        Some(scan)
    }
}

pub(super) fn engine(root: &Path, start: &Path, exe: &Path) -> Option<Engine> {
    // A refresh inspects the destination before it can overwrite any files.
    // An implicit choice must already have a binding from that exact project.
    if (crate::standard::identity().is_some() || settings::pending_candidate())
        && !matches!(
            settings::var("HACK_RUNTIME_BACKEND")?.as_str(),
            "native" | "compose"
        )
    {
        for dir in start.ancestors() {
            if !matches!(inspect(dir)?, Existing::Empty | Existing::Legacy)
                || !inputs::absent(&dir.join(".dev/docker-compose.yml"))
                || !inputs::absent(&dir.join(".dev/hack.toml"))
                || !inputs::absent(&dir.join(".hack/hack.toml"))
            {
                return None;
            }
            if inputs::present(&dir.join(".hack/docker-compose.yml"))? {
                let project = project::Project::exact(dir, &dir.join(".hack"))?;
                let doc = crate::compose::Compose::settings(&project, start)?;
                return match (
                    super::super::configured_engine(Some(&doc))?,
                    crate::standard::selected(dir)?,
                ) {
                    (Some(engine), None) | (None, Some(engine)) => Some(engine),
                    _ => None,
                };
            }
        }
        if let Some(pinned) = super::super::configured_engine(None)? {
            return Some(pinned);
        }
        if settings::pending_candidate() {
            return Some(Engine::Native);
        }
        let available = crate::standard::binary(exe, crate::standard::identity()?).is_some();
        return match crate::standard::machine(available)?.ok()?.0 {
            "native" => Some(Engine::Native),
            "compose" => Some(Engine::Compose),
            _ => None,
        };
    }
    if let Some(engine) = super::super::current_engine() {
        return Some(engine);
    }
    let legacy = root.join(".dev");
    if !inputs::present(&legacy.join("docker-compose.yml"))?
        || !std::env::current_dir().ok()?.starts_with(root)
    {
        return None;
    }
    let config = match inputs::document(&legacy.join("hack.config.json"))? {
        Some(text) => serde_json::from_str(&text).ok()?,
        None => Value::Null,
    };
    super::super::selected_engine(Some((&config, root)))
}
