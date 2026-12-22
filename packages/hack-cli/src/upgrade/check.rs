//! Deadline-bounded read-only upgrade audit. Scope errors to the failed
//! probe. An unreadable live checkout is a blocker, not a prune target.
mod machine;
pub(super) mod project;
mod store;
use super::{
    Cli, Exit,
    registry::{self, Checkout, State},
    render,
    report::{Checks, Finding, Project, Registry, Report, Status, Summary},
    review::Selection,
};
use crate::{
    cli::Invocation,
    output,
    process::{self, QuitSignals},
    settings,
};
use std::{
    path::Path,
    process::ExitCode,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

struct Context<'a> {
    cli: &'a Cli,
    exe: &'a Path,
    global: &'a Path,
    deadline: Instant,
    signal: &'a AtomicUsize,
}

impl Context<'_> {
    /// Git and Docker readers already own, signal and reap their process
    /// groups. Relay cancellation to that owner, then join it. Dropping
    /// the reader on timeout would leave the process running.
    fn timed<T>(&self, limit: Duration, read: impl FnOnce(&Context<'_>) -> T) -> T {
        use std::sync::{atomic::Ordering, mpsc};
        let alarm = AtomicUsize::new(0);
        let deadline = self.deadline.min(Instant::now() + limit);
        let (done, wait) = mpsc::channel::<()>();
        std::thread::scope(|scope| {
            let target = &alarm;
            scope.spawn(move || {
                loop {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    let status = self.signal.load(Ordering::Relaxed);
                    if status != 0 || remaining.is_zero() {
                        target.store(
                            if status == 0 {
                                libc::SIGTERM as usize
                            } else {
                                status
                            },
                            Ordering::Relaxed,
                        );
                        break;
                    }
                    if !matches!(
                        wait.recv_timeout(remaining.min(Duration::from_millis(20))),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                }
            });
            let value = read(&Context {
                signal: &alarm,
                deadline,
                ..*self
            });
            drop(done);
            value
        })
    }

    fn expired(&self) -> bool {
        Instant::now() >= self.deadline || process::interrupted_exit(self.signal).is_some()
    }
}

fn registry_problem(state: &str, path: &Path) -> Finding {
    let path = path.display();
    match state{
        "absent"=>Finding::new("registry",Status::Ok,"No projects are registered."),
        "invalid"=>Finding::new("registry",Status::Blocker,
            "The projects registry is not valid JSON or not a registry, so the projects to upgrade are unknown.")
            .action(format!("Repair {path}, or move it aside and run hack once in each project to register it again; then rerun the upgrade check.")),
        _=>Finding::new("registry",if state=="timeout"{Status::Incomplete}else{Status::Blocker},
            if state=="timeout"{"The projects registry could not be read in time, so the projects to upgrade are unknown."}
            else{"The projects registry exists but cannot be read, so the projects to upgrade are unknown."})
            .action(format!("Check that {path} is readable, then rerun the upgrade check.")),
    }
}

fn summary(r: &Registry, out: &mut Vec<Finding>) {
    let missing = r.missing.len();
    out.push(Finding::new("registry",Status::Ok,format!(
        "{} registered project(s), {} checkout(s) with worktrees: {} live, {missing} dead, {} unreadable.",
        r.projects,r.total,r.live,r.unreadable.len())));
    if missing != 0 {
        let phrase = if missing == 1 {
            "entry points"
        } else {
            "entries point"
        };
        out.push(Finding::new("registry-dead",Status::Warn,format!(
            "{missing} registry {phrase} at a checkout or config that is gone. They are not live projects that failed to read; pruning them only edits the registry."
        )).args(&["projects","prune","--dry-run"]));
    }
    if !r.unchecked.is_empty() {
        out.push(Finding::new("registry-unchecked",Status::Incomplete,format!(
            "{} registered checkout(s) could not be read before the check's deadline (a slow or unavailable filesystem?); they were not checked.",r.unchecked.len()
        )).args(&["upgrade","check"]));
    }
    if r.rejected != 0 {
        out.push(
            Finding::new(
                "registry-rejected",
                Status::Warn,
                format!(
                    "{} registry record(s) are not valid project entries and were skipped.",
                    r.rejected
                ),
            )
            .args(&["projects", "prune", "--dry-run"]),
        );
    }
}

fn describe(c: &Checkout, reason: String) -> Summary {
    Summary {
        name: c.name.clone(),
        project: c.project.clone(),
        root: c.root.to_string_lossy().into_owned(),
        reason,
    }
}

fn classify(r: &mut Registry, c: Checkout, ctx: &Context<'_>) -> Option<Project> {
    let row = c.clone();
    let Some(state) = process::bounded_read(
        ctx.signal,
        ctx.deadline.saturating_duration_since(Instant::now()),
        move || row.classify(),
    ) else {
        r.unchecked
            .push(describe(&c, "not read before the check's deadline".into()));
        return None;
    };
    let root = c.root.to_string_lossy().into_owned();
    let (state, reason, project_dir, findings) = match state {
        State::Missing(reason) => {
            r.missing.push(describe(&c, reason));
            return None;
        }
        State::Unreadable(reason) => {
            r.unreadable.push(describe(&c, reason.clone()));
            let finding = Finding::new(
                "project-config",
                Status::Blocker,
                format!(
                    "This live checkout cannot be read ({reason}), so it cannot be upgraded safely."
                ),
            )
            .args(&["doctor", "--path", &root])
            .action("Fix its permissions or its config file, then rerun the upgrade check.");
            ("unreadable", Some(reason), None, vec![finding])
        }
        State::Live(_) => {
            r.live += 1;
            (
                "live",
                None,
                Some(c.dir.to_string_lossy().into_owned()),
                Vec::new(),
            )
        }
    };
    Some(Project {
        name: c.name,
        project: c.project,
        root,
        project_dir,
        state,
        reason,
        findings,
    })
}

fn registered(ctx: &Context<'_>, out: &mut Checks) {
    let path = ctx.global.with_file_name("projects.json");
    let loaded = if ctx.expired() {
        Err("timeout")
    } else {
        let file = path.clone();
        process::bounded_read(
            ctx.signal,
            ctx.deadline.saturating_duration_since(Instant::now()),
            move || registry::inspect(&file),
        )
        .unwrap_or(Err("timeout"))
    };
    let list = match loaded {
        Ok(list) => list,
        Err(state) => {
            out.registry.state = if state == "timeout" {
                "unreadable"
            } else {
                state
            };
            out.machine.push(registry_problem(state, &path));
            return;
        }
    };
    out.registry = Registry {
        state: "valid",
        projects: list.projects,
        total: list.registered.len(),
        rejected: list.rejected,
        ..Default::default()
    };
    for c in list.registered {
        if let Some(project) = classify(&mut out.registry, c, ctx) {
            out.projects.push(project)
        }
    }
    summary(&out.registry, &mut out.machine);
}

fn native_result(
    cli: &Cli,
    root: &str,
    assessment: crate::native::preflight::Assessment,
) -> Finding {
    use crate::native::preflight::Assessment;
    let key = "native-preflight";
    let Assessment::Compose(counts) = assessment else {
        let mut f = Finding::new(
            key,
            Status::Warn,
            "Not checked: native-preflight failed (unexpected-error).",
        )
        .args(&["doctor", "--path", root]);
        f.diagnostic = Some(serde_json::json!({"code":"unexpected-error","step":key}));
        return f;
    };
    if counts.blockers == 0 && counts.consent == 0 {
        Finding::new(
            key,
            Status::Ok,
            format!(
                "No native configuration blockers ({} warning(s)); runtime setup and runtime review were not checked. Run {}, then {}.",
                counts.warnings,
                cli.command(&["native", "setup"]),
                cli.command(&["doctor", "--native-preflight"])
            ),
        )
    } else {
        Finding::new(
            key,
            Status::Info,
            format!(
                "Native configuration has {} blocker(s) and {} consent item(s); runtime setup and runtime review were not checked. Compose is unaffected.",
                counts.blockers, counts.consent
            ),
        )
    }
}

/// Decide whether the local reader covers each checkout before starting
/// any of the external probes. Preserve registry order in the final report.
fn native_checks(ctx: &Context<'_>, out: &mut Checks) -> Option<()> {
    if out.disabled || !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        return Some(());
    }
    for p in out.projects.iter_mut().filter(|p| p.state == "live") {
        if ctx.expired() {
            break;
        }
        let root = std::path::PathBuf::from(&p.root);
        let dir = std::path::PathBuf::from(p.project_dir.as_ref()?);
        let limit = ctx
            .deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(8));
        let finding = match process::bounded_read(ctx.signal, limit, move || {
            crate::native::preflight::inspect(&root, &dir)
        }) {
            Some(assessment) => native_result(ctx.cli, &p.root, assessment?),
            None => Finding::new(
                "native-preflight",
                Status::Warn,
                format!(
                    "Not checked: it took longer than {} s.",
                    limit.as_secs_f64().round().max(1.)
                ),
            )
            .args(&["doctor", "--path", &p.root]),
        };
        p.findings.push(finding);
    }
    Some(())
}

fn projects(ctx: &Context<'_>, out: &mut Checks) {
    // Operate only on read-only project data. Preserve registry order
    // through classification and use stable collation when rendering.
    let width = out.projects.len().div_ceil(8).max(1);
    std::thread::scope(|scope| {
        for group in out.projects.chunks_mut(width) {
            scope.spawn(move || {
                for checkout in group.iter_mut().filter(|p| p.state == "live") {
                    let mut checks = project::inspect(ctx, checkout);
                    if !checks.iter().any(|f| f.id == "native-preflight") {
                        checks.append(&mut checkout.findings);
                    }
                    checkout.findings = checks;
                }
            });
        }
    });
}

pub(super) fn run(cli: &Cli, exe: &Path, signal: &AtomicUsize) -> Option<Report> {
    let started = Instant::now();
    let generated = output::now();
    let disabled = settings::var("HACK_HOST_PROBES_DISABLE")? == "1";
    let global = settings::absolute(&settings::config_path()?)?;
    let ctx = Context {
        cli,
        exe,
        global: &global,
        signal,
        deadline: started + Duration::from_secs(25),
    };
    let mut out = Checks {
        started,
        generated,
        disabled,
        machine: vec![],
        registry: Registry::default(),
        projects: vec![],
    };
    registered(&ctx, &mut out);
    native_checks(&ctx, &mut out)?;
    std::thread::scope(|scope| {
        let host = scope.spawn(|| {
            ctx.timed(Duration::from_secs(25), |host| {
                let mut results = machine::inspect(host, disabled)?;
                if host.expired() {
                    results.push(
                        Finding::new(
                            "host-probes",
                            Status::Incomplete,
                            "Not checked: the machine checks ran out of time.",
                        )
                        .args(&["upgrade", "check"]),
                    );
                }
                Some(results)
            })
        });
        projects(&ctx, &mut out);
        let mut machine = host.join().ok()??;
        machine.append(&mut out.machine);
        out.machine = machine;
        Some(())
    })?;
    Some(out.finish(cli))
}

pub(super) fn command(cli: &Cli, cmd: &Invocation, exe: &Path) -> Option<Exit> {
    let review = cmd.path == "upgrade review";
    let selected = if review {
        if !cmd.only(&["only", "project", "json"]) {
            return None;
        }
        match Selection::parse(cmd) {
            Ok(s) => Some(s),
            Err(message) => return output::argument(cmd, exe, message),
        }
    } else {
        if !cmd.only(&["verbose", "all", "json"]) {
            return None;
        }
        None
    };
    let signals = QuitSignals::listen().ok()?;
    let report = run(cli, exe, &signals.status)?;
    if let Some(code) = process::interrupted_exit(&signals.status) {
        return Some(Ok(code));
    }
    if let Some(selection) = selected {
        return Some(cli.review(&selection, &report));
    }
    let result = if cli.machine {
        output::result(&report)
    } else {
        output::text(&render::check(
            &report,
            cmd.flag("verbose") || cmd.flag("all"),
        ))
    };
    Some(result.map(|()| {
        if report.ready {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    }))
}
