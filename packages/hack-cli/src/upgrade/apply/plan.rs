use super::{FIXES, Fix, Reason, Report, Request, Selection, State, Target, Work, agent, check};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const OTHER: &str = "Not run: the checkout and snapshot are on different filesystems. Rerun with --project <name> --snapshot-root <private directory on that volume, outside every Git working tree>, or run the checkout's manual fix.";
const UNKNOWN: &str = "Not run: the target or snapshot filesystem could not be checked; inspect its directory permissions before retrying.";

fn blocked(report: &Report) -> String {
    format!(
        "Not run: this checkout has a blocker or a check that could not be performed; fix that first ({} upgrade check lists it).",
        report.cli.command
    )
}

fn unsafe_roots(report: &Report) -> HashSet<&Path> {
    report
        .projects
        .iter()
        .filter(|p| p.findings.iter().any(|f| f.status.required()))
        .map(|p| Path::new(&p.root))
        .collect()
}

pub(super) fn select(report: &Report, selection: &Selection, home: &Path) -> Work {
    let blocked_roots = unsafe_roots(report);
    let dirs: HashMap<_, _> = report
        .projects
        .iter()
        .map(|p| (p.root.as_str(), p.project_dir.as_deref()))
        .collect();
    let mut targets = vec![];
    let mut notes = vec![];
    for &id in FIXES {
        if !selection.only.is_empty() && !selection.only.iter().any(|s| s == id) {
            continue;
        }
        let Some(step) = report.plan.iter().find(|s| s.applies && s.id == id) else {
            continue;
        };
        let fix = Fix::parse(id).expect("known upgrade repair");
        if fix == Fix::AgentIntegrations {
            if selection.project.is_none() {
                targets.push(Target::new(fix, "machine", None, home, None));
            } else {
                notes.push(format!("Agent files under HOME serve every project and are left out with --project; run {} upgrade apply --only agent-integrations without --project for them.",report.cli.command));
            }
        }
        let mut seen = HashSet::new();
        for entry in &step.targets {
            if selection
                .project
                .as_ref()
                .is_some_and(|p| p != &entry.project)
                || !seen.insert(&entry.root)
            {
                continue;
            }
            let root = Path::new(&entry.root);
            let dir = dirs
                .get(entry.root.as_str())
                .copied()
                .flatten()
                .map(PathBuf::from);
            let mut target = Target::new(fix, &entry.scope, Some(entry.project.clone()), root, dir);
            if blocked_roots.contains(root) {
                target.outcome(State::Skipped, Some(blocked(report)))
            }
            targets.push(target);
        }
    }
    Work { targets, notes }
}

fn device(path: &Path) -> Option<u64> {
    for p in path.ancestors() {
        match fs::metadata(p) {
            Ok(m) => return Some(m.dev()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            _ => return None,
        }
    }
    None
}

pub(super) fn files(target: &Target, request: &Request<'_>) -> Vec<PathBuf> {
    match target.fix {
        Fix::IgnoreRules => target.dir.iter().map(|p| p.join(".gitignore")).collect(),
        Fix::AgentIntegrations => {
            agent::upgrade_files(&target.root, request.home, target.project.is_none())
                .into_iter()
                .map(|f| f.path)
                .collect()
        }
        Fix::EnvKeyPermissions => {
            let key = check::project::key::inspect(
                &target.root,
                request.signal,
                Instant::now() + Duration::from_secs(8),
            );
            if key.apply_fix != Some("env-key-permissions") {
                return vec![];
            }
            let mut seen = HashSet::new();
            // SAFETY: getuid takes no inputs.
            let uid = unsafe { libc::getuid() };
            check::project::key::candidates(&target.root, request.signal)
                .into_iter()
                .map(|(_, p)| p)
                .filter(|p| {
                    seen.insert(p.clone())
                        && p.symlink_metadata()
                            .is_ok_and(|m| m.is_file() && m.uid() == uid && m.mode() & 0o077 != 0)
                })
                .collect()
        }
    }
}

pub(super) fn volumes(request: &Request<'_>, root: &Path, work: &mut Work) {
    let expected = device(root);
    for target in &mut work.targets {
        if target.status == State::Skipped {
            continue;
        }
        let files = target
            .files
            .take()
            .unwrap_or_else(|| files(target, request));
        let default = target.dir.as_ref().unwrap_or(&target.root);
        let check = if files.is_empty() {
            std::slice::from_ref(default)
        } else {
            &files
        };
        let status = check.iter().find_map(|p| match (expected, device(p)) {
            (Some(a), Some(b)) if a == b => None,
            (Some(_), Some(_)) => Some((Reason::OtherFilesystem, OTHER)),
            _ => Some((Reason::FilesystemUnknown, UNKNOWN)),
        });
        if let Some((reason, why)) = status {
            target.reason = Some(reason);
            target.outcome(State::Skipped, Some(why.into()));
        } else {
            target.files = Some(files);
        }
    }
    work.targets
        .sort_by_key(|target| target.status == State::Skipped);
}

/// Re-resolve the recorded checkout against a fresh report, without
/// extending the frozen write set to newly discovered files.
pub(super) fn recover(report: &Report, home: &Path, work: &mut Work) {
    let blocked_roots = unsafe_roots(report);
    for target in &mut work.targets {
        let live = match &target.project {
            None => target.root == home && target.fix == Fix::AgentIntegrations,
            Some(name) => {
                target.dir = report
                    .projects
                    .iter()
                    .find(|p| p.project == *name && Path::new(&p.root) == target.root)
                    .and_then(|p| p.project_dir.as_deref())
                    .map(PathBuf::from);
                target.dir.is_some() && !blocked_roots.contains(target.root.as_path())
            }
        };
        target.reason = None;
        if !live {
            target.outcome(State::Skipped, Some(blocked(report)));
        } else if !target.status.finished() {
            target.outcome(State::Planned, None)
        }
    }
}
