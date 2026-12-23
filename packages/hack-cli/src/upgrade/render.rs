//! Text for upgrade check. Fold worktrees into a project only in the
//! summary. Preserve every checkout and dead entry in verbose output.
use super::{
    plan::Step,
    report::{Finding, Report, Status},
    safe,
};
use crate::output;
use std::{collections::BTreeMap, fmt::Write};

fn mark(s: Status) -> &'static str {
    match s {
        Status::Ok => "ok   ",
        Status::Info => "info ",
        Status::Warn => "warn ",
        Status::Incomplete => "UNCHK",
        Status::Blocker => "BLOCK",
    }
}

fn label(id: &str) -> &str {
    match id {
        "project-config" => "unreadable config",
        "project-store" => "project secret store",
        "env-secrets" => "env secrets",
        "env-format" => "legacy env format",
        "env-key" => "env key",
        "env-key-permissions" => "env key permissions",
        "tracked-files" => "tracked machine-local files",
        "ignore-rules" => "outdated .hack/.gitignore",
        "agent-integrations" => "stale agent files",
        _ => id,
    }
}

fn increment(counts: &mut Vec<(&'static str, usize)>, id: &'static str) {
    if let Some((_, n)) = counts.iter_mut().find(|(k, _)| *k == id) {
        *n += 1
    } else {
        counts.push((id, 1))
    }
}

fn machine(report: &Report, lines: &mut Vec<String>) {
    let mut how = format!("{} channel", report.cli.channel);
    if report.cli.candidate_run {
        let _ = write!(how, "; candidate launcher: {}", report.cli.command);
    }
    lines.extend([
        format!("hack {} ({how})", report.cli.version),
        String::new(),
        "Machine".into(),
    ]);
    for finding in &report.machine {
        if finding.id == "registry" && finding.status == Status::Ok {
            continue;
        }
        if finding.id == "registry-dead" {
            let count = report.registry.missing.len();
            let noun = if count == 1 { "entry" } else { "entries" };
            let command = finding.command.as_deref().unwrap_or_default();
            lines.push(format!(
                "  warn  {count} dead registry {noun} (checkout or config gone): {command}"
            ));
        } else {
            lines.push(format!("  {} {}", mark(finding.status), finding.summary))
        }
    }
}

struct Group<'a> {
    name: &'a str,
    count: usize,
    severity: Status,
    hygiene: bool,
    kinds: Vec<(&'static str, usize)>,
}
impl Group<'_> {
    fn add(&mut self, f: &Finding) {
        self.severity = self.severity.min(f.status);
        self.hygiene &=
            f.status == Status::Warn && matches!(f.id, "ignore-rules" | "agent-integrations");
        increment(&mut self.kinds, label(f.id))
    }
    fn line(&self) -> String {
        let mut name = self.name.to_owned();
        if self.count > 1 {
            let n = self.count - 1;
            let _ = write!(name, " (+{n} worktree{})", if n == 1 { "" } else { "s" });
        }
        let names = self
            .kinds
            .iter()
            .map(|&(kind, n)| {
                if n == 1 {
                    kind.to_string()
                } else {
                    format!("{kind} ×{n}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("  {} {name}: {names}", mark(self.severity))
    }
}

fn projects(report: &Report, lines: &mut Vec<String>) {
    let mut counts = Vec::new();
    let mut groups = BTreeMap::new();
    for project in &report.projects {
        let group = groups.entry(&project.project).or_insert_with(|| Group {
            name: &project.project,
            count: 0,
            severity: Status::Ok,
            hygiene: true,
            kinds: vec![],
        });
        group.count += 1;
        for finding in project.findings.iter().filter(|f| f.status.needs_work()) {
            group.add(finding);
            increment(&mut counts, finding.id)
        }
    }
    lines.extend(
        counts
            .into_iter()
            .map(|(id, n)| format!("  {n} checkout(s): {}", label(id))),
    );
    lines.push(String::new());
    let r = &report.registry;
    let unchecked = if r.unchecked.is_empty() {
        String::new()
    } else {
        format!(", {} not checked", r.unchecked.len())
    };
    lines.push(format!("Projects: {} registered, {} checkout(s) with worktrees: {} live, {} dead, {} unreadable{unchecked}.",
        r.projects,r.total,r.live,r.missing.len(),r.unreadable.len()));
    let total = groups.len();
    let mut shown = groups
        .into_values()
        .filter(|g| g.severity.needs_work())
        .collect::<Vec<_>>();
    if shown.is_empty() {
        return;
    }
    shown.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| output::locale_cmp(a.name, b.name))
    });
    let n = shown.len();
    let hygiene = shown.iter().filter(|g| g.hygiene).count();
    lines.push(format!("With findings: {n} of {total} project(s), {hygiene} hygiene only; blocking/unchecked first (--verbose shows every checkout):"));
    lines.extend(shown.iter().take(12).map(Group::line));
    if n > 12 {
        lines.push(format!(
            "  … and {} more project(s); the plan below covers them.",
            n - 12
        ))
    }
}

fn verbose(report: &Report, lines: &mut Vec<String>) {
    if !report.registry.missing.is_empty() {
        let names = report
            .registry
            .missing
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        lines.extend([String::new(), format!("Dead entries: {names}")]);
    }
    for p in &report.projects {
        lines.extend([String::new(), format!("Checkout {} ({})", p.name, p.root)]);
        for f in &p.findings {
            lines.push(format!("  {} {}", mark(f.status), f.summary));
            if f.status.needs_work() {
                if let Some(command) = &f.command {
                    lines.push(format!("        {command}"))
                }
                if let Some(action) = &f.action {
                    lines.push(format!("        manual: {action}"))
                }
            }
        }
    }
}

fn step(s: &Step) -> String {
    let tag = match s.status {
        "blocker" => "[blocker] ",
        "incomplete" => "[not checked] ",
        _ => "",
    };
    let mut line = format!("  {}. {tag}", s.order);
    if s.count > 1 {
        let _ = write!(
            line,
            "{}, {} checkouts{}: ",
            label(s.id),
            s.count,
            if s.applies { " (apply)" } else { "" }
        );
    }
    if let Some(command) = &s.command {
        line.push_str(command)
    } else {
        let _ = write!(line, "manual: {}", s.action.as_ref().unwrap_or(&s.why));
    }
    if s.count == 1 {
        let _ = write!(
            line,
            "   ({}{})",
            s.scope,
            if s.applies { ", apply" } else { "" }
        );
    }
    if s.count == 0 && s.command.is_some() {
        let _ = write!(
            line,
            " — {}",
            if s.id == "snapshot" {
                "save recovery files"
            } else {
                &s.why
            }
        );
    }
    if s.applies {
        let skipped = s.targets.iter().filter(|t| !t.apply_eligible).count();
        if skipped > 0 {
            let _ = write!(line, " ({skipped} blocked/unchecked; apply skips them)");
        }
    }
    if s.command.is_some()
        && let Some(action) = &s.action
    {
        let _ = write!(line, " — {action}");
    }
    line
}

fn plan(r: &Report, lines: &mut Vec<String>) {
    lines.push(String::new());
    if r.plan.is_empty() {
        lines.push(
            if r.ready {
                "Nothing to do: this machine and its projects are ready."
            } else {
                "No step to suggest, but the check is not complete; see below."
            }
            .into(),
        );
    } else {
        lines.push("Plan".into());
        lines.extend(r.plan.iter().map(step));
    }
    let cli = &r.cli.command;
    if r.plan.iter().any(|s| s.applies) {
        lines.push(format!("  Steps marked (apply) run for all their checkouts with {cli} upgrade apply (--dry-run to preview, --project <name> for one project)."));
    }
    lines.push(String::new());
    if !r.blockers.is_empty() {
        let keys = r
            .blockers
            .iter()
            .take(5)
            .map(|f| format!("{} {}", f.scope, f.id))
            .collect::<Vec<_>>()
            .join(", ");
        let mut line = format!("Blocked by: {keys}");
        if r.blockers.len() > 5 {
            let _ = write!(line, " and {} more", r.blockers.len() - 5);
        }
        lines.extend([line, String::new()]);
    }
    if !r.incomplete.is_empty() {
        let n = r.incomplete.len();
        lines.push(format!("Not checked ({n}):"));
        for f in r.incomplete.iter().take(5) {
            lines.push(format!("  {} {}: {}", f.scope, f.id, f.summary))
        }
        if n > 5 {
            lines.push(format!(
                "  … and {} more ({cli} upgrade check --verbose).",
                n - 5
            ))
        }
        lines.push(String::new());
    }
    if let Some(next) = &r.next_command {
        lines.push(format!("Next: {next}"))
    } else if let Some(action) = &r.next_action {
        lines.push(format!("Next (manual): {action}"))
    }
}

pub(super) fn check(report: &Report, all: bool) -> String {
    let mut lines = Vec::new();
    machine(report, &mut lines);
    projects(report, &mut lines);
    if all {
        verbose(report, &mut lines)
    }
    plan(report, &mut lines);
    lines.push(String::new());
    lines
        .iter()
        .map(|line| safe(line))
        .collect::<Vec<_>>()
        .join("\n")
}
