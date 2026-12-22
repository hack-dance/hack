//! A completion edge is conditional on the dependent actually starting.
//! Only such an edge can extend the idle deadline. An explicitly declared
//! one-shot may exit successfully without making any other service wait.
use super::*;
use serde_yaml_ng::Value as Yaml;
use std::collections::{BTreeSet, HashSet};

#[derive(Default)]
pub(super) struct Rules {
    pub completed: HashSet<String>,
    pub watch: HashSet<String>,
    edges: Vec<(String, String, bool)>,
}

use crate::compose::registry::label;

fn literal(value: &Yaml) -> Option<&str> {
    value.as_str().filter(|s| !s.contains('$'))
}

impl Rules {
    pub(super) fn prepare(
        selection: &Selection,
        cmd: &Invocation,
        requested: &[&str],
    ) -> Option<Self> {
        let active = selection.active_profiles(cmd)?;
        let mut rules = Self::default();
        for (key, spec) in selection.yaml.get("services")?.as_mapping()? {
            let name = key.as_str()?;
            if spec.get("restart").and_then(Yaml::as_str) == Some("no")
                || label(spec, "hack.service.one-shot")
            {
                rules.completed.insert(name.into());
            }
            let Some(deps) = spec.get("depends_on") else {
                continue;
            };
            if deps.is_sequence() {
                continue;
            }
            let enabled = match spec.get("profiles") {
                Some(value) => value
                    .as_sequence()?
                    .iter()
                    .map(literal)
                    .collect::<Option<Vec<_>>>()?
                    .into_iter()
                    .any(|p| active.contains(p) || active.contains("*")),
                None => true,
            };
            for (dependency, condition) in deps.as_mapping()? {
                let Some(value) = condition.get("condition") else {
                    continue;
                };
                if literal(value)? != "service_completed_successfully" {
                    continue;
                }
                let dependency = literal(dependency)?;
                if !crate::compose::service_name(dependency) {
                    return None;
                }
                rules.edges.push((name.into(), dependency.into(), enabled));
                if (requested.is_empty() && enabled)
                    || requested.contains(&name)
                    || requested.contains(&dependency)
                {
                    rules.completed.insert(dependency.into());
                    // A targeted start uses --no-deps. It must not borrow
                    // time from an unrelated container with this same name.
                    if requested.is_empty() {
                        rules.watch.insert(dependency.into());
                    }
                }
            }
        }
        Some(rules)
    }

    pub(super) fn interruption(
        &self,
        scope: &Scope,
        list: impl FnOnce() -> Result<String, Error>,
        previous: Option<&Warning>,
        defer_warning: bool,
    ) -> Result<Option<Warning>, Error> {
        if scope.cmd.path == "up" || self.edges.is_empty() {
            return Ok(None);
        }
        let rows = ownership::rows(&list()?)?;
        let mut present = HashSet::new();
        let mut running = BTreeSet::new();
        for row in &rows {
            let Some(name) = row["Service"].as_str() else {
                continue;
            };
            if ownership::label(&row["Labels"], "com.docker.compose.oneoff")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            {
                continue;
            }
            present.insert(name);
            if row["State"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("running"))
                && (scope.requested.is_empty() || scope.requested.contains(&name))
            {
                running.insert(name);
            }
        }
        let mut names = running
            .into_iter()
            .filter(|name| {
                self.edges.iter().any(|(dependent, dependency, enabled)| {
                    dependency == name && (*enabled || present.contains(dependent.as_str()))
                })
            })
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if names.is_empty() {
            return Ok(None);
        }
        names.sort_by(|a, b| output::locale_cmp(a, b));
        let pending = names
            .iter()
            .filter(|name| previous.is_none_or(|known| !known.names.contains(name)))
            .map(String::as_str)
            .collect::<Vec<_>>();
        if !pending.is_empty()
            && !scope.cmd.flag("json")
            && crate::prompt::available(scope.cmd).ok_or_else(conflict)?
        {
            let question = format!(
                "The one-shot service {} is still running (for example migrations). hack {} stops it mid-run. Continue?",
                pending.join(", "),
                scope.cmd.path
            );
            if scope.confirm(&question, false)? != Some(true) {
                let message = format!(
                    "INFO: Not stopped: {} keeps running. Run hack {} again once hack ps shows it exited.",
                    names.join(", "),
                    scope.cmd.path
                );
                stream::line(io::stdout(), &message, scope.signal).map_err(|_| conflict())?;
                return Err(Error::Prerequisite {
                    code: "E_CANCELLED",
                    message: if scope.cmd.path == "restart" && !scope.requested.is_empty() {
                        "ERROR: Restart cancelled; nothing was stopped.".into()
                    } else {
                        String::new()
                    },
                    detail: None,
                });
            }
        }
        let message = format!(
            "hack {} interrupted the one-shot service {} while it was still running; its work (for example migrations) may be incomplete. Check its logs before relying on it.",
            scope.cmd.path,
            names.join(", ")
        );
        if !defer_warning {
            stream::line(io::stderr(), &format!("WARN: {message}"), scope.signal)
                .map_err(|_| conflict())?;
        }
        Ok(Some(Warning { names, message }))
    }
}

pub(super) struct Warning {
    names: Vec<String>,
    message: String,
}
impl Warning {
    pub(super) fn report(self, data: &mut Value) {
        data["interrupted"] = json!(self.names);
        data["warnings"] = json!([self.message]);
    }
}
