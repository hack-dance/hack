//! A selection is read-only. A worktree belongs to its original registration
//! even if the primary was missing or could not be classified in time.
use super::{Cli, Exit, plan::REASONS, report::Report, safe};
use crate::{cli::Invocation, output, settings};
use serde_json::json;
use std::{collections::BTreeSet, process::ExitCode};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    pub only: Vec<String>,
    #[serde(deserialize_with = "super::manifest::required")]
    pub project: Option<String>,
}

impl Selection {
    pub fn parse(cmd: &Invocation) -> Result<Self, &'static str> {
        let only: Vec<_> = cmd
            .value("only")
            .unwrap_or("")
            .split(',')
            .map(settings::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if cmd.value("only").is_some() && only.is_empty() {
            return Err(if cmd.path == "upgrade apply" {
                "--only needs a supported fix id (see --help)."
            } else {
                "--only needs a finding id."
            });
        }
        let project = cmd.value("project").map(settings::trim).map(str::to_owned);
        if project.as_ref().is_some_and(|p| p.is_empty()) {
            return Err("--project needs a registered project name.");
        }
        Ok(Self { only, project })
    }

    pub fn validate(&self, report: &Report) -> Result<(), (&'static str, String)> {
        let Some(name) = &self.project else {
            return Ok(());
        };
        if !report.projects.iter().any(|p| &p.project == name) {
            return Err((
                "unknown-project",
                format!(
                    "No live registered project has that name; nothing was changed. {} upgrade check lists them.",
                    report.cli.command
                ),
            ));
        }
        let live = report
            .projects
            .iter()
            .map(|p| (&p.name, &p.project, &p.root));
        let others = report
            .registry
            .missing
            .iter()
            .chain(&report.registry.unchecked)
            .map(|p| (&p.name, &p.project, &p.root));
        let roots = live
            .chain(others)
            .filter(|(n, p, _)| n == p && *p == name)
            .map(|(_, _, r)| r)
            .collect::<BTreeSet<_>>();
        if roots.len() > 1 {
            return Err(("ambiguous-project","Several registered projects have that name; nothing was changed. Run without --project, or rename one of them.".into()));
        }
        Ok(())
    }

    fn reasons(&self) -> Option<Vec<(&'static str, &'static str)>> {
        if self.only.is_empty() {
            return Some(REASONS.to_vec());
        }
        self.only
            .iter()
            .map(|id| REASONS.iter().copied().find(|(k, _)| k == id))
            .collect()
    }
}

impl Cli {
    fn refused_review(&self, message: &str) -> Exit {
        if self.machine {
            output::result(json!({"status":"refused","message":message}))?
        } else {
            output::text(&safe(message))?
        }
        Ok(ExitCode::FAILURE)
    }
    pub(super) fn review(&self, selection: &Selection, report: &Report) -> Exit {
        let Some(reasons) = selection.reasons() else {
            return self.refused_review("--only takes env-secrets, env-format, env-key or tracked-files; nothing was changed.");
        };
        if let Err((_, message)) = selection.validate(report) {
            return self.refused_review(&message);
        }
        let mut lines = reasons
            .iter()
            .map(|(id, why)| format!("{id}: {why}"))
            .collect::<Vec<_>>();
        let mut checkouts = Vec::new();
        for p in &report.projects {
            if selection.project.as_ref().is_some_and(|s| s != &p.project) {
                continue;
            }
            let findings = p
                .findings
                .iter()
                .filter(|f| f.status.needs_work() && reasons.iter().any(|(id, _)| f.id == *id))
                .collect::<Vec<_>>();
            if !findings.is_empty() {
                checkouts.push((p, findings))
            }
        }
        if self.machine {
            let reasons = reasons
                .iter()
                .map(|(id, reason)| json!({"id":id,"reason":reason}))
                .collect::<Vec<_>>();
            let checkouts=checkouts.iter().map(|(p,findings)|json!({"scope":p.name,"root":p.root,"project":p.project,"findings":findings})).collect::<Vec<_>>();
            output::result(
                json!({"status":"review","report_version":1,"changed":false,"checkouts":checkouts,"reasons":reasons}),
            )?;
        } else {
            let count = checkouts.len();
            lines.insert(0,format!("Review: {count} affected checkout(s). Read-only; no fix or command was executed."));
            for (index, (p, findings)) in checkouts.into_iter().enumerate() {
                lines.push(String::new());
                lines.push(format!("{}/{count} {} ({})", index + 1, p.name, p.root));
                for f in findings {
                    lines.push(format!("  {} {}: {}", f.status.as_str(), f.id, f.summary));
                    if let Some(action) = &f.action {
                        lines.push(format!("  Decision: {action}"))
                    }
                    if f.id != "env-format"
                        && let Some(command) = &f.command
                    {
                        lines.push(format!("  Suggested command (not executed): {command}"))
                    }
                }
            }
            output::text(&lines.iter().map(|s| safe(s)).collect::<Vec<_>>().join("\n"))?;
        }
        Ok(ExitCode::SUCCESS)
    }
}
