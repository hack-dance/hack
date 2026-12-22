//! Extended project metadata. Read only names, source kinds, file and
//! worktree observations. Never start a build or resolve environment values.
mod git;
use super::{sessions, view::Project};
use crate::{
    compose::{self, Compose},
    config, inputs,
    output::{self, display},
    project, settings,
};
use git::Git;
use serde::Serialize;
use serde_json::{Value, json};
use serde_yaml_ng::Value as Yaml;
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Meta {
    ownership: Value,
    config_error: (),
    git: Git,
    hack_branches: Value,
    env: Value,
    sessions: Value,
    compose_build: Builds,
}

#[derive(Serialize, Default)]
struct Builds {
    services: Vec<Build>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Build {
    service: String,
    build: bool,
    context: Option<String>,
    dockerfile: Option<String>,
    dockerfile_path: Option<PathBuf>,
    dockerfile_exists: Option<bool>,
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

impl Builds {
    fn read(dir: &Path) -> Option<Self> {
        let mut services = Vec::new();
        let Some(doc) = inputs::document(&dir.join("docker-compose.yml"))? else {
            return Some(Self::default());
        };
        if !inputs::ordinary_yaml(&doc) {
            return None;
        }
        let yaml: Yaml = serde_yaml_ng::from_str(&doc).ok()?;
        for (name, entry) in yaml
            .get("services")
            .and_then(Yaml::as_mapping)
            .into_iter()
            .flatten()
        {
            if !entry.is_mapping() {
                continue;
            }
            let raw = entry.get("build").unwrap_or(&Yaml::Null);
            let build = raw.is_string() || raw.is_mapping();
            let context = raw
                .as_str()
                .or_else(|| raw.get("context").and_then(Yaml::as_str))
                .map(settings::trim)
                .filter(|s| !s.is_empty());
            let filename = raw
                .get("dockerfile")
                .and_then(Yaml::as_str)
                .map(settings::trim)
                .unwrap_or("Dockerfile");
            let path = if build {
                Some(settings::absolute(
                    &dir.join(context.unwrap_or_default()).join(filename),
                )?)
            } else {
                None
            };
            services.push(Build {
                service: name.as_str()?.to_string(),
                build,
                context: context.map(String::from),
                dockerfile: (build && !filename.is_empty()).then(|| filename.to_string()),
                dockerfile_exists: path.as_ref().map(|p| p.exists()),
                dockerfile_path: path,
            });
        }
        services.sort_by(|a, b| output::locale_cmp(&a.service, &b.service));
        Some(Self { services })
    }
}
impl Meta {
    pub(super) fn read(p: &Project, all: &[sessions::Seen], signal: &AtomicUsize) -> Option<Self> {
        let root = Path::new(p.row["repoRoot"].as_str()?);
        let dir = Path::new(p.row["projectDir"].as_str()?);
        let (env, hack_branches, compose_build) = if p.checkout.present {
            let project = project::Project::exact(root, dir)?;
            let config = Compose::settings(&project, root)?;
            let env = config::project_env_metadata(&project, &config, signal)?;
            let branches = if p.checkout.branches.is_null() {
                compose::branch_metadata(&project)?.json
            } else {
                p.checkout.branches.clone()
            };
            let build = Builds::read(dir)?;
            if !project.unchanged() {
                return None;
            }
            (env, branches, build)
        } else {
            (
                json!({"contractPath":dir.join("hack.env.default.yaml"),"contractExists":true,
                "contractParseError":format!("ENOENT: no such file or directory, scandir '{}'",dir.display()),
                "vars":[],"missingRequired":[]}),
                json!({"path":dir.join("hack.branches.json"),"parseError":null,"branches":[]}),
                Builds::default(),
            )
        };
        Some(Self {
            ownership: json!({"mode":"local","ownerType":"user","ownerId":null,"managedBy":"local"}),
            config_error: (),
            git: Git::read(root, signal),
            hack_branches,
            env,
            sessions: sessions::metadata(&p.name, all),
            compose_build,
        })
    }
    pub fn render(&self, out: &mut dyn Write, color: bool) -> io::Result<()> {
        writeln!(out, "\nMeta")?;
        display::write_kv(
            &mut *out,
            "",
            &[
                ("Ownership mode", text(&self.ownership["mode"])),
                ("Owner type", text(&self.ownership["ownerType"])),
                ("Owner id", text(&self.ownership["ownerId"])),
                ("Managed by", text(&self.ownership["managedBy"])),
            ],
        )?;
        self.git.render(out, color)?;
        if let Some(values) = self.sessions["sessions"]
            .as_array()
            .filter(|v| !v.is_empty())
        {
            let rows = values
                .iter()
                .map(|s| {
                    [
                        text(&s["name"]),
                        text(&s["backend"]),
                        yes(s["attached"] == true),
                    ]
                })
                .collect::<Vec<_>>();
            writeln!(out, "\nSessions")?;
            display::write_table(&mut *out, ["Name", "Backend", "Attached"], &rows, color)?;
        }
        if self.env["vars"].as_array().is_some_and(|v| !v.is_empty()) {
            let missing = self.env["missingRequired"]
                .as_array()
                .into_iter()
                .flatten()
                .map(text)
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(out, "\nEnv")?;
            display::write_kv(
                &mut *out,
                "",
                &[
                    ("Contract", yes(self.env["contractExists"] == true)),
                    ("Missing required", &missing),
                ],
            )?;
        }
        if let Some(branches) = self.hack_branches["branches"]
            .as_array()
            .filter(|v| !v.is_empty())
        {
            let rows = branches
                .iter()
                .map(|b| {
                    [
                        text(&b["slug"]),
                        text(&b["name"]),
                        text(&b["note"]),
                        text(&b["last_used_at"]),
                    ]
                })
                .collect::<Vec<_>>();
            writeln!(out, "\nHack branches")?;
            display::write_table(
                &mut *out,
                ["Slug", "Name", "Note", "Last used"],
                &rows,
                color,
            )?;
        }
        if !self.compose_build.services.is_empty() {
            let rows = self
                .compose_build
                .services
                .iter()
                .map(|s| {
                    [
                        s.service.as_str(),
                        yes(s.build),
                        s.context.as_deref().unwrap_or(""),
                        s.dockerfile.as_deref().unwrap_or(""),
                        s.dockerfile_exists.map(yes).unwrap_or(""),
                    ]
                })
                .collect::<Vec<_>>();
            writeln!(out, "\nService build")?;
            display::write_table(
                out,
                ["Service", "Build", "Context", "Dockerfile", "Exists"],
                &rows,
                color,
            )?;
        }
        Ok(())
    }
}
