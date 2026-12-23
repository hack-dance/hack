use super::patch::{self, Splice};
use crate::project::target::identifier;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_yaml_ng::{Mapping, Value};
mod layout;

pub(super) struct Error(pub &'static str, pub String);
pub(super) type Result<T> = std::result::Result<T, Error>;
impl Error {
    pub(super) fn unsupported() -> Self {
        Self("E_CONFIG_INVALID","Use block-style Compose mappings without includes or YAML merges before adding a catalog service.".into())
    }
}
#[derive(Deserialize)]
struct Recipe {
    name: String,
    image: String,
    command: Option<String>,
    env_names: Vec<String>,
    volumes: IndexMap<String, String>,
}
#[derive(Serialize)]
pub(super) struct Plan<'a> {
    file: &'a str,
    pub service: String,
    pub credentials: Vec<String>,
    pub diff: String,
    pub revision: String,
    pub saved: bool,
    schema: &'static str,
    #[serde(skip)]
    pub updated: String,
}

fn mapping(text: &str) -> Result<Mapping> {
    serde_yaml_ng::from_str::<Value>(text)
        .ok()
        .and_then(|v| match v {
            Value::Mapping(m) => Some(m),
            _ => None,
        })
        .ok_or_else(Error::unsupported)
}

// Build the expected document separately from the byte splices. Parsing the
// result must prove that all unrelated values, including multiline scalars,
// are still identical and the new keys occur exactly where intended.
fn extend(root: &mut Mapping, key: &str, lines: &[String]) -> Result<()> {
    let additional = mapping(&lines.join("\n"))?;
    let current = root.entry(key.into()).or_insert(Value::Null);
    if current.is_null() {
        *current = Value::Mapping(Mapping::new());
    }
    let map = current.as_mapping_mut().ok_or_else(Error::unsupported)?;
    for (k, v) in additional {
        if map.insert(k, v).is_some() {
            return Err(Error::unsupported());
        }
    }
    Ok(())
}
pub(super) fn prepare<'a>(
    text: &str,
    file: &'a str,
    id: &str,
    name: Option<&str>,
) -> Result<Plan<'a>> {
    let recipes: Vec<Recipe> = serde_json::from_str(include_str!(
        "../../../../../../src/lib/service-catalog.json"
    ))
    .expect("bundled service catalog");
    let recipe = recipes
        .into_iter()
        .find(|entry| entry.name == id)
        .ok_or_else(|| {
            Error(
                "E_USAGE",
                "Unknown catalog ID. Choose redis, postgres, mysql, mongodb, minio, or mailpit."
                    .into(),
            )
        })?;
    let name = name.unwrap_or(&recipe.name);
    if name.len() > 128 || !identifier(name, false) {
        return Err(Error("E_USAGE","Provide a valid Compose service name (up to 128 letters, digits, dots, underscores or hyphens).".into()));
    }
    let mut root = mapping(text)?;
    if root.contains_key("include") || root.contains_key("<<") {
        return Err(Error::unsupported());
    }
    let doc = layout::Document::read(text)?;
    if root.get("services").is_some_and(|v| v.get(name).is_some()) {
        return Err(Error(
            "E_PATH_CONFLICT",
            format!("Service \"{name}\" already exists."),
        ));
    }
    let key = if name == recipe.name {
        name.to_string()
    } else {
        serde_json::to_string(name).map_err(|_| Error::unsupported())?
    };
    let mut body = vec![format!("{key}:"), format!("  image: {}", recipe.image)];
    if let Some(command) = recipe.command {
        body.push(format!("  command: {command}"));
    }
    if !recipe.env_names.is_empty() {
        body.push("  environment:".into());
        body.extend(recipe.env_names.iter().map(|k| format!("    {k}: null")));
    }
    let mut volumes = vec![];
    if !recipe.volumes.is_empty() {
        body.push("  volumes:".into());
        for (suffix, path) in recipe.volumes {
            let mount = format!("{name}-{suffix}");
            body.push(format!("    - {mount}:{path}"));
            volumes.push(format!("{mount}: {{}}"));
        }
    }
    let services = root.get("services");
    let new_section = services.is_none();
    let mut edits = vec![doc.insert("services", services, &body)?];
    extend(&mut root, "services", &body)?;
    if !volumes.is_empty() {
        let current = root.get("volumes");
        if volumes
            .iter()
            .any(|line| current.is_some_and(|v| v.get(line.trim_end_matches(": {}")).is_some()))
        {
            return Err(Error(
                "E_PATH_CONFLICT",
                "A catalog volume name already exists. Choose a different service name.".into(),
            ));
        }
        let edit = doc.insert("volumes", current, &volumes)?;
        // When two splices share an offset, finish the existing section first.
        if new_section && current.is_some() {
            edits.insert(0, edit)
        } else {
            edits.push(edit)
        }
        extend(&mut root, "volumes", &volumes)?;
    }
    let patch = patch::build(text, file, edits, doc.eol)?;
    if mapping(&patch.updated)? != root {
        return Err(Error::unsupported());
    }
    Ok(Plan {
        file,
        service: name.to_owned(),
        credentials: recipe.env_names,
        diff: patch.diff,
        updated: patch.updated,
        revision: patch.revision,
        saved: false,
        schema: "hack.service-add.v1",
    })
}
