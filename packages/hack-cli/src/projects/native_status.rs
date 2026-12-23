//! Metadata shared by the native status views. An observation must not
//! register a project, start a daemon, or rewrite an autostart preference.
use super::{Engines, autostart::Global, checkout, registry, settings};
use crate::{output, project::Project};
use serde::Serialize;
use serde_json::Value;
use std::{io, path::Path};

/// Native status describes one checkout. A global Compose listing would
/// otherwise silently report the wrong runtime when no project was selected.
pub(super) fn without_project(
    exe: &Path,
    json: bool,
    source: &str,
) -> Option<io::Result<std::process::ExitCode>> {
    use crate::native;
    let binary = settings::var("HACK_NATIVE_BINARY")?;
    let override_path = settings::trim(&binary);
    let platform = override_path
        .is_empty()
        .then(native::host_platform_refusal)
        .flatten();
    if let Some(reason) = platform {
        return Some(unsupported(json, source, &reason));
    }
    let available = if override_path.is_empty() {
        native::installed(exe)?
    } else {
        Path::new(override_path).is_absolute()
    };
    if available {
        native::selected_home()?;
    }
    Some((|| {
        if !json {
            selection(source)?;
        }
        if !available {
            return output::closed(
                json,
                "Native (preview) requires the standard Apple Silicon macOS Hack install with its bundled runtime. Linux KVM builds are development-only; native project graph commands are unavailable. Reinstall Hack (https://github.com/hack-dance/hack/blob/main/docs/versions/v5/install.md#turn-on-the-native-engine-preview) or run with HACK_RUNTIME_BACKEND=compose.",
            );
        }
        if !json {
            crate::authored::info(native::PREVIEW_NOTICE)?;
        }
        output::usage(
            json,
            "status",
            "Native backend is selected: hack status observes one native project. Run it inside a project or pass --project <name>.",
        )
    })())
}

pub(super) fn unsupported(
    json: bool,
    source: &str,
    reason: &str,
) -> io::Result<std::process::ExitCode> {
    if !json {
        selection(source)?;
    }
    output::failure(json, "E_UNSUPPORTED_PLATFORM", reason)
}

fn selection(source: &str) -> io::Result<()> {
    use std::io::Write;
    let mut out = io::stdout().lock();
    writeln!(out)?;
    header(&mut out, source)
}

fn header(out: &mut dyn io::Write, source: &str) -> io::Result<()> {
    let label = if source == "environment" {
        "HACK_RUNTIME_BACKEND"
    } else {
        source
    };
    writeln!(out, "Engine  Native (preview) ({label})")
}

#[derive(Serialize, PartialEq)]
struct Policy {
    engine: &'static str,
    engine_source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    engine_reason: Option<&'static str>,
    provider: Option<()>,
    autostart: Value,
    autostart_global: Value,
}

fn registration<'a>(data: &'a Value, project: &Project) -> &'a Value {
    registry::entries(data)
        .find_map(|(row, _)| {
            if let Some(id) = project.registered_id() {
                return (row["id"] == id).then_some(row);
            }
            let main = row["projectDir"]
                .as_str()
                .is_some_and(|dir| Path::new(dir) == project.dir);
            let linked = row["worktrees"].as_array().is_some_and(|trees| {
                trees.iter().any(|tree| {
                    tree["path"]
                        .as_str()
                        .is_some_and(|root| Path::new(root) == project.root)
                })
            });
            (main || linked).then_some(row)
        })
        .unwrap_or(&Value::Null)
}

impl Policy {
    pub fn read(project: &Project, config: &Value) -> Option<Self> {
        let path = match settings::activated_cli_home().ok()? {
            Some(home) => home.join("hack.config.json"),
            None => settings::config_path()?,
        };
        if !path.is_absolute() {
            return None;
        }
        let engines = Engines::read(&path, None)?;
        let (engine, source) = engines.select(checkout::engine(config)?);
        if engine != "native" && source != "default" {
            return None;
        }
        let data = registry::read(&path.with_file_name("projects.json"))?;
        let global = Global::read(&data)?;
        let intent = global.project(registration(&data, project));
        Some(Self {
            engine: "native",
            engine_source: source,
            engine_reason: crate::standard::bound_runtime().map(|_| "eligible"),
            provider: None,
            autostart: serde_json::to_value(intent).ok()?,
            autostart_global: serde_json::to_value(global).ok()?,
        })
    }
}

#[derive(Serialize)]
pub(crate) struct NativeSummary {
    #[serde(flatten)]
    policy: Policy,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    routes: Vec<crate::routes::Ready>,
}

impl NativeSummary {
    pub fn read(
        project: &Project,
        config: &Value,
        inspect: impl FnOnce() -> Option<Vec<crate::routes::Ready>>,
    ) -> Option<Box<Self>> {
        let policy = Policy::read(project, config)?;
        let routes = inspect()?;
        if Policy::read(project, config)? != policy || !project.unchanged() {
            return None;
        }
        Some(Box::new(Self { policy, routes }))
    }

    pub fn services<'a>(
        out: &mut dyn io::Write,
        rows: impl Iterator<Item = [&'a str; 4]>,
    ) -> io::Result<()> {
        let mut table = vec![vec![
            "NATIVE SERVICE".into(),
            "CONTAINER".into(),
            "STATE".into(),
            "HEALTH".into(),
        ]];
        table.extend(rows.map(|row| row.into_iter().map(str::to_owned).collect()));
        output::table_to(out, &table, &format!("{} service(s)", table.len() - 1))
    }
    pub fn header(&self, out: &mut dyn io::Write) -> io::Result<()> {
        header(out, self.policy.engine_source)
    }

    pub fn footer(&self, out: &mut dyn io::Write) -> io::Result<()> {
        for route in &self.routes {
            writeln!(out, "{}", route.lines())?;
        }
        if self.policy.autostart["enabled"] == true {
            let state = if self.policy.autostart["paused"] == true {
                "paused"
            } else {
                "always-on"
            };
            let last = &self.policy.autostart["last_result"];
            writeln!(out, "Autostart  {state}")?;
            writeln!(
                out,
                "Last autostart  {}",
                output::label(last["status"].as_str().unwrap_or("not attempted"))
            )?;
            writeln!(
                out,
                "Autostart reason  {}",
                output::label(last["reason"].as_str().unwrap_or(""))
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved::direct::tests::fixture;
    use serde_json::json;

    #[test]
    fn status_uses_the_parent_registration_for_a_linked_checkout_only() {
        let (_base, project, other) = fixture();
        let mut row = json!({
            "id": "abc", "name":"shop", "repoRoot":other,
            "projectDir": other.join(".hack"), "projectDirName":".hack",
            "createdAt":"2025-02-25T00:00:00Z",
            "autostart": { "branch": "develop", "paused": true,
                           "lastAttemptBootId": null, "lastResult":null }
        });
        let global = Global::default();
        let intent = |row: &Value| {
            let registry = json!({"projects":[row]});
            serde_json::to_value(global.project(registration(&registry, &project))).unwrap()
        };
        assert_eq!(intent(&row)["enabled"], false);
        row["worktrees"] = json!([{"path":project.root.join("nested")}]);
        assert_eq!(intent(&row)["enabled"], false);
        row["worktrees"] = json!([{"path":project.root}]);
        let linked = intent(&row);
        assert_eq!(linked["branch"], "develop");
        assert_eq!(linked["state"], "paused");
        row["worktrees"] = json!([]);
        row["projectDir"] = json!(project.dir);
        row["repoRoot"] = json!(project.root);
        assert_eq!(intent(&row), linked);
        row["autostart"] = json!({});
        assert_eq!(intent(&row)["state"], "needs_attention");
    }
}
