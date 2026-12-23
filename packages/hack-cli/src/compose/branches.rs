//! The checked-in branch catalog holds identity and creation time. Only
//! the usage sidecar changes when a project runs on a particular machine.
use super::{Compose, run, target, usage};
use crate::{
    cli::Invocation,
    inputs::{self, Format, Prior},
    output, process,
    project::{self, Project},
    saved::Directory,
    settings,
};
use hack_config_compiler::MAX_INPUT_BYTES;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    io::{self, Write},
    path::Path,
    process::{ExitCode, Stdio},
};

const FILE: &str = "hack.branches.json";
const SCHEMA: &str = "https://schemas.hack.local/hack.branches.schema.json";
type ResultCode = io::Result<ExitCode>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    #[serde(rename = "$schema")]
    schema: Option<String>,
    version: u8,
    branches: Vec<Branch>,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Branch {
    name: String,
    slug: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_used_at: Option<String>,
    // The compatibility writer spreads the old record, then appends new
    // properties. Keep the tracked bytes stable even on a first note.
    #[serde(flatten, skip_deserializing)]
    appended: IndexMap<&'static str, String>,
}

fn parse(text: Option<&str>) -> Option<Registry> {
    let Some(text) = text else {
        return Some(Registry {
            schema: None,
            version: 1,
            branches: vec![],
        });
    };
    let doc = hack_config_compiler::read_document(text.as_bytes()).ok()?;
    inputs::import_budget(&doc)?;
    let mut data: Registry = serde_json::from_str(text).ok()?;
    if data.version != 1
        || data
            .branches
            .iter()
            .any(|entry| entry.slug.is_empty() || entry.name.is_empty())
    {
        return None;
    }
    for entry in &mut data.branches {
        for value in [
            &mut entry.note,
            &mut entry.created_at,
            &mut entry.last_used_at,
        ] {
            if value.as_deref() == Some("") {
                *value = None;
            }
        }
    }
    Some(data)
}

fn failure(message: &str) -> ResultCode {
    output::diagnostic(&format!("ERROR: {message}"));
    Ok(ExitCode::FAILURE)
}

fn list(mut registry: Registry, usage: IndexMap<String, String>, color: bool) -> ResultCode {
    if registry.branches.is_empty() {
        output::display::commands("Branches", &["No branches registered for this project."])?;
    } else {
        registry
            .branches
            .sort_by(|a, b| output::locale_cmp(&a.slug, &b.slug));
        let rows = registry
            .branches
            .iter()
            .map(|entry| {
                [
                    entry.name.as_str(),
                    entry.slug.as_str(),
                    entry.note.as_deref().unwrap_or_default(),
                    entry.created_at.as_deref().unwrap_or_default(),
                    usage
                        .get(&entry.slug)
                        .map(String::as_str)
                        .or(entry.last_used_at.as_deref())
                        .unwrap_or_default(),
                ]
            })
            .collect::<Vec<_>>();
        let mut out = io::stdout().lock();
        writeln!(out, "\nBranches")?;
        output::display::write_table(
            &mut out,
            ["Name", "Slug", "Note", "Created", "Last used"],
            &rows,
            color,
        )?;
    }
    Ok(ExitCode::SUCCESS)
}

fn open(project: &Project, doc: &Value, cmd: &Invocation, slug: &str) -> Option<ResultCode> {
    let preference = cmd
        .value("prefer")
        .or_else(|| doc.pointer("/open/prefer").and_then(Value::as_str))
        .unwrap_or("auto");
    let preference = settings::trim(preference).to_ascii_lowercase();
    if !matches!(&*preference, "auto" | "dev" | "alias") {
        return Some(output::usage(
            false,
            &cmd.path,
            "--prefer must be 'auto', 'alias', or 'dev'",
        ));
    }
    let Some(host) = run::selected_host(project, doc, Some(slug), &preference)? else {
        return Some(output::usage(
            false,
            &cmd.path,
            "OAuth alias host is unavailable. Enable oauth.enabled or use --prefer dev.",
        ));
    };
    let url = format!("https://{host}");
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Some((|| {
        output::text(&format!("Opening {url}"))?;
        let result = process::tool(opener)
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match result {
            Ok(status) => Ok(ExitCode::from(status.code().unwrap_or(1) as u8)),
            Err(_) => failure("Unable to start the browser opener."),
        }
    })())
}

struct Change<'a> {
    project: &'a Project,
    directory: Directory,
    file: &'a Path,
    prior: Prior,
    doc: &'a Value,
    cmd: &'a Invocation,
}

impl Change<'_> {
    fn write(
        self,
        mut data: Registry,
        usage: Option<usage::Update>,
        message: String,
    ) -> ResultCode {
        data.schema = Some(SCHEMA.into());
        let mut bytes = serde_json::to_vec_pretty(&data)?;
        bytes.push(b'\n');
        if bytes.len() > MAX_INPUT_BYTES || self.prior.readonly() {
            return failure("The branch registry is too large or read-only.");
        }
        let validate = || {
            if self.project.unchanged()
                && Prior::read(self.file).as_ref() == Some(&self.prior)
                && Compose::settings(self.project, target::start(self.cmd, self.project)).as_ref()
                    == Some(self.doc)
                && Project::select(self.cmd).ok().as_ref() == Some(self.project)
            {
                Ok(())
            } else {
                Err(io::Error::other("branch selection changed"))
            }
        };
        let result = if self.prior.text.as_deref().map(str::as_bytes) == Some(&bytes) {
            validate()
        } else {
            self.directory.publish_project(
                c"hack.branches.json",
                &bytes,
                self.prior.perms(),
                validate,
            )
        };
        if result.is_err() {
            return failure(
                "Could not update the selected branch registry. Check the project and retry.",
            );
        }
        if let Some(warning) = usage.and_then(usage::Update::record) {
            output::diagnostic(&warning);
        }
        output::text(&message)?;
        Ok(ExitCode::SUCCESS)
    }

    fn apply(self, mut data: Registry, name: &str, slug: &str) -> Option<ResultCode> {
        if self.cmd.path == "branch remove" {
            let matches = |entry: &Branch| {
                entry.slug == slug || entry.name.to_lowercase() == name.to_lowercase()
            };
            let removed = data
                .branches
                .iter()
                .filter(|b| matches(b))
                .map(|b| b.slug.as_str())
                .collect::<Vec<_>>();
            if removed.is_empty() {
                output::diagnostic(&format!("WARN: No branch matched \"{name}\"."));
                return Some(Ok(ExitCode::SUCCESS));
            }
            let update = usage::Update::forget(self.project, &removed)?;
            data.branches.retain(|b| !matches(b));
            return Some(self.write(data, update, format!("Removed branch \"{slug}\".")));
        }

        let now = output::now();
        let update = usage::Update::recorded_at(self.project, slug, now.clone())?;
        let note = self
            .cmd
            .value("note")
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let action = if let Some(entry) = data.branches.iter_mut().find(|b| b.slug == slug) {
            entry.name = name.into();
            if let Some(note) = note {
                if entry.note.is_some() {
                    entry.note = Some(note);
                } else {
                    entry.appended.insert("note", note);
                }
            }
            if entry.created_at.is_none() {
                entry.appended.insert("created_at", now);
            }
            "Updated"
        } else {
            data.branches.push(Branch {
                name: name.into(),
                slug: slug.into(),
                note,
                created_at: Some(now),
                last_used_at: None,
                appended: IndexMap::new(),
            });
            "Added"
        };
        Some(self.write(data, Some(update), format!("{action} branch \"{slug}\"")))
    }
}

pub fn branches(cmd: &Invocation) -> Option<ResultCode> {
    if !cmd.only(&[
        "path",
        "project",
        "no-interactive",
        "@name",
        "note",
        "prefer",
    ]) {
        return None;
    }
    let project = Project::select(cmd).ok()?;
    let start = target::start(cmd, &project);
    let cfg = project.dir.join("hack.config.json");
    let marked = inputs::document(&cfg)?.is_some_and(|text| {
        serde_json::from_str::<Value>(&text)
            .is_ok_and(|value| value.get("schema_version").is_some())
    });
    match inputs::format_at(&project.root, marked)? {
        Format::Conflict => return Some(inputs::conflict(false)),
        Format::Native => return Some(inputs::legacy_only(false)),
        Format::Legacy => (),
    }
    let doc = Compose::settings(&project, start)?;
    let color = settings::color()?;
    let name = cmd.value("@name").map(settings::trim).unwrap_or_default();
    let slug = project::slug(&name.to_lowercase()).unwrap_or_else(|| "branch".into());
    if cmd.path != "branch list" && name.is_empty() {
        let _ = project::registration::touch_branch(&project, &doc);
        return Some(output::usage(
            false,
            &cmd.path,
            "Missing required argument: name",
        ));
    }
    if cmd.path == "branch open" {
        let _ = project::registration::touch_branch(&project, &doc);
        return Some(
            open(&project, &doc, cmd, &slug)
                .unwrap_or_else(|| failure("Could not select the project host.")),
        );
    }
    let file = project.dir.join(FILE);
    let directory = Directory::hold(&project.dir, false)?;
    let Some(prior) = Prior::read(&file) else {
        return Some(failure("Could not safely read hack.branches.json."));
    };
    let data = parse(prior.text.as_deref());
    let _ = project::registration::touch_branch(&project, &doc);
    let Some(data) = data else {
        return Some(failure(&format!(
            "Failed to parse {}: Invalid hack.branches.json format",
            file.display()
        )));
    };
    if cmd.path == "branch list" {
        return Some(list(
            data,
            usage::last_used(&project).unwrap_or_default(),
            color,
        ));
    }
    Some(
        Change {
            project: &project,
            directory,
            file: &file,
            prior,
            doc: &doc,
            cmd,
        }
        .apply(data, name, &slug)
        .unwrap_or_else(|| failure("Could not prepare the branch usage update.")),
    )
}

/// Use the same sidecar precedence as branch list without touching it.
pub(crate) struct BranchMetadata {
    pub json: Value,
    pub names: IndexMap<String, Option<String>>,
}
pub(crate) fn branch_metadata(project: &Project) -> Option<BranchMetadata> {
    let file = project.dir.join(FILE);
    let text = crate::inputs::document(&file)?;
    let mut data = parse(text.as_deref())?;
    let usage = usage::observed(project)?;
    for b in &mut data.branches {
        if let Some(value) = usage.get(&b.slug) {
            b.last_used_at = Some(value.last_used_at.clone());
        }
    }
    Some(BranchMetadata {
        json: serde_json::json!({"path":file,"parseError":null,"branches":data.branches}),
        names: usage.into_iter().map(|(slug, e)| (slug, e.name)).collect(),
    })
}
