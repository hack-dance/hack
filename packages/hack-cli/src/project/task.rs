//! Read-only task catalog. Only a reviewed recipe can carry argv into the
//! result. A refusal records closed reasons and, for stale pins, digests.
mod pins;
mod program;
mod recipe;
use super::{
    inspection::{
        Failure::{self, Catalog, Defer},
        RULES, Read, Request, Selected,
    },
    target::Target,
};
use crate::{output, settings};
use hack_runtime_core::Hex;
use recipe::Recipe;
pub(super) use recipe::reviewed;
use serde::Serialize;
use serde_json::Value;
use serde_yaml_ng::Value as Yaml;
use sha2::{Digest, Sha256};
use std::{io, path::Path};

const FILE: &str = "tasks.json";
const LIMIT: usize = 256 * 1024;
const EXECUTION: &str = "unavailable (read-only catalog)";

pub(super) fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

#[derive(Serialize)]
pub(super) struct Refusal {
    pub reason: &'static str,
    stage: &'static str,
    retry: &'static str,
    provisional: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    missing_capabilities: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unknown_capabilities: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale: Option<pins::Stale>,
}

impl Refusal {
    fn new(reason: &'static str) -> Self {
        Self {
            reason,
            stage: "recipe",
            retry: RULES["recipe"][reason]["retry"]
                .as_str()
                .expect("generated recipe refusal"),
            provisional: true,
            missing_capabilities: None,
            unknown_capabilities: None,
            stale: None,
        }
    }
}

#[derive(Serialize)]
struct CatalogInfo {
    file: &'static str,
    present: bool,
    sha256: Option<String>,
}

#[derive(Serialize)]
struct Entry {
    index: usize,
    id: Option<String>,
    #[serde(flatten)]
    verdict: Verdict,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Verdict {
    Reviewed { recipe: Box<Recipe> },
    Refused { refusal: Refusal },
}

impl Verdict {
    fn refused(reason: &'static str) -> Self {
        Self::Refused {
            refusal: Refusal::new(reason),
        }
    }
}

#[derive(Serialize)]
pub(super) struct Snapshot {
    schema: &'static str,
    provisional: bool,
    observed_at: String,
    authority: &'static str,
    execution: &'static str,
    target: Target,
    catalog: CatalogInfo,
    #[serde(flatten)]
    data: Data,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Data {
    List { tasks: Vec<Entry> },
    Inspect { task: Box<Recipe> },
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Hex(Sha256::digest(bytes)))
}

fn read(dir: &Path) -> Read<Option<Vec<u8>>> {
    let path = dir.join(FILE);
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Defer),
        Ok(m) if !m.is_file() => return Err(Catalog("catalog_invalid")),
        Ok(m) if m.len() > LIMIT as u64 => return Err(Catalog("catalog_too_large")),
        _ => (),
    }
    settings::read_regular(&path, LIMIT)
        .map(Some)
        .map_err(|_| Defer)
}

fn parse(bytes: &[u8]) -> Read<Vec<Value>> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let mut data: Value = serde_json::from_slice(bytes).map_err(|e| {
        if e.is_syntax() || e.is_eof() {
            Catalog("catalog_parse_failed")
        } else {
            Defer
        }
    })?;
    if data["schema"] != "hack.tasks.v0" || data.as_object().is_none_or(|m| m.len() != 2) {
        return Err(Catalog("catalog_invalid"));
    }
    match data["tasks"].take() {
        Value::Array(entries) if entries.len() <= 64 => Ok(entries),
        _ => Err(Catalog("catalog_invalid")),
    }
}

fn evaluate(
    bytes: &[u8],
    target: &Target,
    definitions: &Yaml,
    request: &Request,
    selected: &Selected,
) -> Read<Vec<Entry>> {
    let entries = parse(bytes)?;
    let ids = entries
        .iter()
        .map(|entry| {
            entry["id"]
                .as_str()
                .filter(|id| valid_id(id))
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    let mut pins = pins::Reader::new(&selected.project.root, request.signal);
    let mut tasks = Vec::with_capacity(entries.len());
    for (index, entry) in entries.into_iter().enumerate() {
        let id = ids[index].clone();
        let verdict = if id.is_none() {
            Verdict::refused("recipe_invalid")
        } else if ids.iter().filter(|other| **other == id).count() != 1 {
            Verdict::refused("ambiguous_task")
        } else {
            recipe::evaluate(entry, target, definitions, &mut pins)?
        };
        tasks.push(Entry { index, id, verdict });
    }
    Ok(tasks)
}

impl Snapshot {
    pub fn read(
        request: &Request,
        selected: &Selected,
        target: Target,
        definitions: &Yaml,
    ) -> Read<Self> {
        let dir = &selected.project.dir;
        let before = read(dir)?;
        let tasks = match &before {
            Some(bytes) => evaluate(bytes, &target, definitions, request, selected)?,
            None => Vec::new(),
        };
        if read(dir)? != before {
            return Err(Catalog("catalog_changed_during_read"));
        }
        target.recheck(request, selected)?;
        let (schema, data) = if let Some(id) = request.cmd.value("@task") {
            let entry = tasks
                .into_iter()
                .find(|e| e.id.as_deref() == Some(id))
                .ok_or(Catalog("task_not_found"))?;
            match entry.verdict {
                Verdict::Refused { refusal } => return Err(Failure::Recipe(Box::new(refusal))),
                Verdict::Reviewed { recipe } => {
                    ("hack.task.inspect.v0", Data::Inspect { task: recipe })
                }
            }
        } else {
            ("hack.task.list.v0", Data::List { tasks })
        };
        Ok(Self {
            schema,
            provisional: true,
            observed_at: output::now(),
            authority: "none",
            execution: "unavailable",
            target,
            catalog: CatalogInfo {
                file: FILE,
                present: before.is_some(),
                sha256: before.as_deref().map(hash),
            },
            data,
        })
    }

    pub fn emit(&self, json: bool) -> io::Result<()> {
        if json {
            return output::result(self);
        }
        let tasks = match &self.data {
            Data::Inspect { task } => return task.emit(),
            Data::List { tasks } => tasks,
        };
        let rows = tasks
            .iter()
            .map(|entry| {
                let key = entry
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("#{}", entry.index));
                let value = match &entry.verdict {
                    Verdict::Reviewed { recipe } => format!("reviewed: {}", recipe.summary),
                    Verdict::Refused { refusal } => format!("refused: {}", refusal.reason),
                };
                (key, value)
            })
            .collect::<Vec<_>>();
        let mut entries = vec![
            ("Project", self.target.project.name.as_str()),
            ("Instance", self.target.instance.compose_project.as_str()),
            (
                "Env overlay",
                self.target.env.overlay.as_deref().unwrap_or("base"),
            ),
            (
                "Catalog",
                if self.catalog.present {
                    "present"
                } else {
                    "absent"
                },
            ),
            ("Execution", EXECUTION),
        ];
        entries.extend(rows.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        output::display::kv("Task catalog", &entries)
    }
}
