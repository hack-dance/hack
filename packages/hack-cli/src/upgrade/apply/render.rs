use super::{Exit, Fix, Request, Target, Work, json, output, safe};
use indexmap::IndexMap;
use std::{collections::HashSet, path::PathBuf, process::ExitCode};

fn preview(targets: &[Target]) -> Vec<String> {
    let mut fixes: IndexMap<Fix, (usize, HashSet<&PathBuf>)> = IndexMap::new();
    let mut files = HashSet::<&PathBuf>::new();
    let mut roots = HashSet::new();
    for target in targets {
        roots.insert(&target.root);
        files.extend(target.paths());
        let (count, paths) = fixes.entry(target.fix).or_default();
        *count += 1;
        paths.extend(target.paths());
    }
    let mut lines = vec![format!(
        "Preview: {} step(s), {} checkout/scope(s), {} candidate file(s). Nothing changed.",
        fixes.len(),
        roots.len(),
        files.len()
    )];
    for (fix, (count, paths)) in fixes {
        lines.push(format!(
            "  {}: {count} checkout/scope(s), {} candidate file(s).",
            fix.label(),
            paths.len()
        ))
    }
    lines.push("File paths: add --verbose (or --json for full detail).".into());
    lines.push(String::new());
    lines
}

fn outcomes(status: &str, work: &Work, verbose: bool) -> Vec<String> {
    let mut lines = if work.targets.is_empty() {
        vec!["Nothing for upgrade apply to do.".to_owned()]
    } else if status == "dry-run" {
        preview(&work.targets)
    } else {
        vec![]
    };
    let mut groups = IndexMap::new();
    for target in &work.targets {
        groups
            .entry((target.fix, target.status, target.message.as_deref()))
            .or_insert_with(Vec::new)
            .push(target.scope.as_str());
    }
    for ((fix, state, message), scope) in groups {
        let count = scope.len();
        let names = scope[..count.min(3)].join(", ");
        let more = if count > 3 {
            format!(" and {} more", count - 3)
        } else {
            String::new()
        };
        lines.push(format!(
            "{}: {} in {count} ({names}{more})",
            fix.label(),
            state.label()
        ));
        if let Some(text) = message {
            lines.push(format!("  {text}"))
        }
    }
    if status == "dry-run" && verbose {
        lines.extend(
            work.targets
                .iter()
                .flat_map(Target::paths)
                .map(|p| format!("  {}", p.display())),
        );
    }
    if status == "blocked" {
        lines.push("Nothing ran: every selected target was skipped; see the reasons above.".into())
    }
    lines.extend(work.notes.iter().map(|n| format!("Note: {n}")));
    lines
}

impl Request<'_> {
    pub(super) fn finish(&self, status: &str, work: &Work) -> Exit {
        if self.cli.machine {
            output::result(
                json!({"status":status,"notes":work.notes,"targets":work.targets,"rollback_command":null,"resume_command":null,"after":null}),
            )?
        } else {
            output::text(
                &outcomes(status, work, self.verbose)
                    .iter()
                    .map(|s| safe(s))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )?
        }
        Ok(if status == "blocked" {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        })
    }
}

impl Request<'_> {
    pub(super) fn completed(
        &self,
        work: &Work,
        coverage: &super::journal::Coverage,
        done: bool,
        after: Option<&super::Report>,
    ) -> Exit {
        let manifest = &coverage.manifest_path;
        let journal = manifest.with_file_name("journal.json");
        let rollback = self.cli.rollback_command(manifest);
        let resume =
            self.cli
                .command(&["upgrade", "apply", "--resume", &manifest.to_string_lossy()]);
        let status = if done { "applied" } else { "partial" };
        let backups = work
            .targets
            .iter()
            .filter_map(|t| t.backup_manifest.as_ref())
            .collect::<indexmap::IndexSet<_>>();
        if self.cli.machine {
            let after=after.map(|r|{
                let plan=r.plan.iter().map(|s|json!({"id":s.id,"status":s.status,"count":s.count,"applies":s.applies})).collect::<Vec<_>>();
                json!({"ready":r.ready,"plan":plan,"next_command":r.next_command,"next_action":r.next_action})
            });
            let backups = backups.into_iter().collect::<Vec<_>>();
            output::result(
                json!({"status":status,"targets":work.targets,"notes":work.notes,"coverage":coverage,
                "journal_path":journal,"agent_backups":backups,"rollback_command":rollback,"resume_command":resume,"after":after}),
            )?;
        } else {
            let mut lines = outcomes(status, work, self.verbose);
            let gaps = if coverage.complete {
                String::new()
            } else {
                format!(
                    "; not a complete recovery point ({} gap(s), listed in the journal)",
                    coverage.gaps.len()
                )
            };
            lines.push(String::new());
            lines.push(format!(
                "Snapshot {}: {} file(s){gaps}.",
                coverage.snapshot_id, coverage.files
            ));
            lines.push(format!("Journal: {}", journal.display()));
            if !done {
                lines.push(format!("To resume: {resume}"))
            }
            lines.push(format!("To put the files back: {rollback}"));
            for path in backups {
                if path != manifest {
                    let command = self.cli.command(&[
                        "setup",
                        "migrate",
                        "--rollback-manifest",
                        &path.to_string_lossy(),
                    ]);
                    lines.push(format!("To put removed agent files back: {command}"))
                }
            }
            if let Some(r) = after {
                lines.push(String::new());
                lines.push(if r.ready {
                    "Check after apply: ready.".into()
                } else {
                    format!(
                        "Check after apply: {} step(s) remain.",
                        r.plan.iter().filter(|s| s.id != "snapshot").count()
                    )
                });
                if let Some(next) = &r.next_command {
                    lines.push(format!("Next: {next}"))
                }
            }
            output::text(&lines.iter().map(|s| safe(s)).collect::<Vec<_>>().join("\n"))?
        }
        Ok(if done {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        })
    }
}
