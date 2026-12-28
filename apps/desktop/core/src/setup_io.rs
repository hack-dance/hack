//! Setup I/O, separate from the pure evidence model. No observer starts a service.
use crate::{
    setup::{self, CheckScope, Report, SafeAction},
    source::{DoctorTarget, LiveSource},
};
use std::time::{Duration, Instant};

impl LiveSource {
    /// One bounded setup refresh, including native observations and doctor.
    pub fn read_setup(&self) -> Report {
        self.read_setup_for(CheckScope::Full)
    }

    pub fn read_setup_for(&self, scope: CheckScope) -> Report {
        let mut report = self.read_setup_scoped(scope, Duration::from_secs(120));
        if let Some(choice) = crate::source::Source::cli_choice(self)
            && let Some(saved) = choice.saved_selection()
            && report.cli_program.as_deref().map(std::path::Path::new) == Some(saved)
            && let Some(path) = report
                .cards
                .iter_mut()
                .find(|c| c.id == "install-path" && c.status == setup::Status::NeedsAttention)
        {
            path.status = setup::Status::Passed;
            path.detail = format!(
                "Desktop uses your saved executable {}. {}",
                saved.display(),
                path.detail
            );
            path.remedy = setup::Remedy::None;
        }
        report.cards.retain(|card| scope.includes(&card.id));
        report
    }

    /// Budget seam for bounded adapter tests; live callers use `read_setup`.
    pub fn read_setup_within(&self, budget: Duration) -> Report {
        self.read_setup_scoped(CheckScope::Full, budget)
    }

    fn read_setup_scoped(&self, scope: CheckScope, budget: Duration) -> Report {
        let deadline = Instant::now() + budget;
        let left = || {
            deadline
                .saturating_duration_since(Instant::now())
                .saturating_sub(Duration::from_secs(2))
        };
        // Setup checks are the explicit refresh: search PATH again, validate
        // and pin, so later automatic reads reuse this executable.
        let selected = self.runner.rediscover().and_then(|p| {
            p.into_os_string()
                .into_string()
                .map_err(|_| crate::runner::RunError::Spawn("CLI path is not UTF-8".into()))
        });
        let context = crate::execution::ExecutionContext::capture(&self.runner);
        let runner = match (&selected, &context) {
            (Ok(program), Ok(context)) => context
                .runner(program)
                .map(|r| r.with_term_grace(Duration::from_secs(2))),
            (Err(e), _) => Err(e.to_string()),
            (_, Err(e)) => Err(e.clone()),
        };
        let runner = match runner {
            Ok(r) => r,
            Err(reason) => {
                let mut report = setup::derive(
                    Err(&reason),
                    None,
                    None,
                    None,
                    &[],
                    setup::Platform::current(),
                );
                report.force_cli_gate = matches!(selected, Err(crate::runner::RunError::NotFound));
                report.cli_program = selected.ok();
                return report;
            }
        };
        let cli = if left().is_zero() {
            Err(crate::runner::RunError::Timeout { after: budget })
        } else {
            runner.version_selection(Duration::from_secs(5).min(left()))
        };
        // Only a confirmed compatible CLI may read any subsequent checks.
        let identity = match cli {
            Ok(identity) => identity,
            Err(error) => {
                let mut report = setup::derive(
                    Err(&error.to_string()),
                    None,
                    None,
                    None,
                    &[],
                    setup::Platform::current(),
                );
                report.force_cli_gate = matches!(error, crate::runner::RunError::NotFound);
                report.cli_program = selected.ok();
                return report;
            }
        };
        let cli = identity.version.clone();
        let backend = identity.backend.clone().or_else(|| {
            context
                .as_ref()
                .ok()?
                .value("HACK_RUNTIME_BACKEND")
                .map(str::to_owned)
        });
        let identify = |report: &mut Report| {
            report.cli_program = selected.as_ref().ok().cloned();
            report.cli_version = Some(cli.clone());
            report.backend = backend.clone();
            report.context = context.as_ref().ok().cloned();
        };
        let options = crate::source::doctor_options(&runner, Duration::from_secs(5).min(left()));
        let compatibility = match &options {
            Ok(options) if let Some(flag) = options.missing_setup_option() => Some((
                setup::Status::VersionMismatch,
                format!(
                    "Hack {cli} does not support doctor {flag}. Select or update the CLI for this app."
                ),
            )),
            _ if !setup::supported_cli(&cli) => Some((
                setup::Status::VersionMismatch,
                setup::unsupported_cli_detail(&cli),
            )),
            Err(reason) => Some((setup::Status::Unknown, reason.clone())),
            _ => None,
        };
        if let Some((status, reason)) = compatibility {
            let mut report = setup::derive(
                Err(&reason),
                None,
                None,
                None,
                &[],
                setup::Platform::current(),
            );
            identify(&mut report);
            report.cards[0].status = status;
            report.cards[0].detail.clone_from(&reason);
            report.cards[0].checks.push(setup::Check {
                id: "install-capabilities".into(),
                status,
                detail: reason,
                not_checked: false,
            });
            report.force_cli_gate = status == setup::Status::VersionMismatch;
            return report;
        }
        let install_checks = options.is_ok_and(|o| o.install_checks).then(|| {
            crate::source::read_doctor_report(
                &runner,
                &["doctor", "--install-checks", "--json"],
                None,
                Duration::from_secs(8).min(left()),
            )
        });
        let finish_cli = |report: &mut Report| {
            identify(report);
            if let Some(checks) = install_checks {
                setup::add_install_checks(report, checks);
            } else {
                report.cards[0]
                    .detail
                    .push_str(" · Detailed install checks require a newer CLI.");
            }
        };
        if scope == CheckScope::Cli && backend.is_some() {
            let mut report =
                setup::derive(Ok(&cli), None, None, None, &[], setup::Platform::current());
            finish_cli(&mut report);
            return report;
        }
        let daemon = if scope == CheckScope::Cli || left().is_zero() {
            None
        } else {
            crate::source::read_daemon_status(&runner, Duration::from_secs(5).min(left())).ok()
        };
        // CLI projects writes the registry even with --no-daemon. Until R18,
        // only a matching daemon snapshot is allowed, including during setup.
        let client = (scope != CheckScope::Cli)
            .then(|| self.effective_daemon(daemon.as_ref()))
            .flatten();
        let socket = client.as_ref().and_then(|d| d.status().ok());
        let check_projects = matches!(
            scope,
            CheckScope::Full | CheckScope::Docker | CheckScope::Network
        );
        let mut projects = socket
            .as_ref()
            .filter(|s| {
                if !check_projects {
                    return false;
                }
                // Equal versions, or ones the CLI reports as compatible.
                cli == s.version
                    || daemon
                        .as_ref()
                        .and_then(|d| d.get("api_compatible"))
                        .and_then(serde_json::Value::as_bool)
                        == Some(true)
            })
            .and(client.as_ref())
            .and_then(|d| d.projects().ok());
        if matches!(scope, CheckScope::Full | CheckScope::Docker)
            && let Some(p) = &mut projects
        {
            for row in p.projects.iter_mut().filter(|p| p.is_native()) {
                if row.status != "missing"
                    && let Some(root) = &row.repo_root
                    && !left().is_zero()
                {
                    row.native = runner
                        .clone()
                        .with_env("HACK_RUNTIME_BACKEND", "native")
                        .run_json(
                            &["ps", "--json"],
                            Some(std::path::Path::new(root)),
                            Duration::from_secs(10).min(left()),
                        )
                        .ok();
                }
            }
        }
        let compose_projects = projects
            .as_ref()
            .is_some_and(|p| p.projects.iter().any(|row| !row.is_native()));
        let runs = if check_projects || (scope == CheckScope::Cli && backend.is_none()) {
            let mut targets = projects
                .as_ref()
                .map(DoctorTarget::from_projects)
                .unwrap_or_default();
            match scope {
                CheckScope::Docker => targets.clear(),
                CheckScope::Network => targets.retain(|target| target.native),
                _ => {}
            }
            // A registered Compose project needs Compose engine evidence. On a fresh
            // machine observe the selected launcher's actual default.
            let machine_runner = if compose_projects {
                runner.clone().with_env("HACK_RUNTIME_BACKEND", "compose")
            } else {
                runner.clone()
            };
            let observer = LiveSource::new(machine_runner, None);
            observer.doctor_runs_within(
                &targets,
                Duration::from_secs(90).min(left()),
                Duration::from_secs(60),
            )
        } else {
            Vec::new()
        };
        let mut report = setup::derive_for_backend(
            Ok(&cli),
            projects.as_ref(),
            socket.as_ref().map(|d| d.version.as_str()),
            daemon.as_ref(),
            &runs,
            setup::Platform::current(),
            setup::observed_backend(&runs).or(if compose_projects {
                Some("compose")
            } else {
                backend.as_deref()
            }),
        );
        finish_cli(&mut report);
        if cfg!(target_os = "macos")
            && let Some(card) = report.cards.iter_mut().find(|c| c.id == "docker")
        {
            card.remedy = setup::Remedy::DockerEngines(crate::docker_engine::installed(
                std::path::Path::new("/Applications"),
                &runner.env_value("PATH").unwrap_or_default(),
            ));
        }
        if report.backend.is_none() && !compose_projects {
            report.backend = setup::observed_backend(&runs).map(str::to_owned);
        }
        if let Some(machine) = runs.iter().find(|run| run.project.is_none())
            && let Err(why) = &machine.result
        {
            report.cards.push(setup::card(
                "machine-doctor",
                "Machine Doctor",
                (setup::Status::Unknown, why.clone()),
                setup::Remedy::None,
            ));
        }
        setup::qualify_login(&mut report, daemon.as_ref());
        // A hackd at another version that another install's CLI also uses
        // (they share this home): never offer to restart it, which would
        // replace that install's daemon. Same rule as the project list.
        if let (Some(running), Some(client)) = (&socket, &client)
            && running.version != cli
        {
            match self.install_sharing(&runner, client.socket()) {
                Ok(Some(other)) => {
                    setup::mark_shared_home(&mut report, &running.version, &cli, &other)
                }
                Ok(None) => {}
                Err(reason) => {
                    for card in &mut report.cards {
                        if matches!(
                            card.id.as_str(),
                            "daemon" | "install-shared-home" | "install-daemon-version"
                        ) {
                            card.status = setup::Status::Unknown;
                            card.detail.clone_from(&reason);
                            card.remedy = setup::Remedy::None;
                        }
                    }
                }
            }
        }
        // Copy commands run the checked CLI with its checked context, never
        // whichever `hack` the user's terminal finds first.
        for (short, args, doc) in [
            (
                "hack daemon restart",
                ["daemon", "restart"],
                "https://github.com/hack-dance/hack/blob/next/docs/architecture.md#daemon",
            ),
            (
                "hack update",
                ["update", ""],
                "https://github.com/hack-dance/hack/blob/next/docs/cli.md",
            ),
        ] {
            let args: Vec<String> = args
                .iter()
                .filter(|a| !a.is_empty())
                .map(|a| (*a).to_owned())
                .collect();
            let bound = report.command(args).and_then(|c| c.display()).ok();
            for card in &mut report.cards {
                if card.remedy == setup::Remedy::Copy(short.into()) {
                    card.remedy = bound
                        .clone()
                        .map(setup::Remedy::Copy)
                        .unwrap_or_else(|| setup::Remedy::Doc(doc.into()));
                }
            }
        }
        report
    }
}

/// Only these two fixed non-admin actions may run inside setup. Output is bounded
/// and memory-only. Callers must refresh evidence even after an exit of zero.
/// The ownership preflight for installing hackd's login service, run fresh
/// right before the command: this Hack home must own the service, and the
/// daemon status read now must not refuse an install.
///
/// # Errors
/// Why the install must not run, for the line on the setup step.
pub fn install_preflight(checked: &Report) -> Result<(), String> {
    let context = checked
        .context
        .as_ref()
        .ok_or("Execution context has not been checked")?;
    if let Some(why) = context.install_refusal() {
        return Err(why.into());
    }
    let program = checked
        .cli_program
        .as_deref()
        .ok_or("CLI has not been checked")?;
    let runner = context
        .runner(program)?
        .with_env("HACK_MCP_COMMAND", program);
    let status = crate::source::read_daemon_status(&runner, Duration::from_secs(5))?;
    if let Some(why) = setup::installation_refusal(Some(&status), Some(context)) {
        return Err(format!("{why}; no install was attempted"));
    }
    Ok(())
}

pub fn run_safe(action: SafeAction, checked: &Report) -> String {
    let execute = || -> Result<(String, String, Option<i32>), String> {
        if !checked.cli_ready()
            || !checked.cards.iter().any(|c| {
                c.remedy == setup::Remedy::Run(action) && c.status != setup::Status::Passed
            })
        {
            return Err("Action is not supported by the checked setup report".into());
        }
        let context = checked
            .context
            .as_ref()
            .ok_or("Execution context has not been checked")?;
        if action == SafeAction::InstallDaemon
            && let Some(why) = context.install_refusal()
        {
            return Err(why.into());
        }
        let program = checked
            .cli_program
            .as_deref()
            .ok_or("CLI has not been checked")?;
        // The CLI starts or installs the daemon by invoking itself; without
        // this selector it would prefer whatever `hack` is first on PATH.
        let runner = context
            .runner(program)?
            .with_env("HACK_MCP_COMMAND", program);
        if action == SafeAction::InstallDaemon {
            let status = crate::source::read_daemon_status(&runner, Duration::from_secs(5))?;
            if let Some(why) = setup::installation_refusal(Some(&status), Some(context)) {
                return Err(format!("{why}; no install was attempted"));
            }
        }
        let mut args = action.args().to_vec();
        args.push("--no-interactive");
        runner
            .run_raw(&args, None, Duration::from_secs(120))
            .map_err(|e| e.to_string())
    };
    match execute() {
        Ok((out, err, code)) => format!(
            "Command exit: {code:?}. Checking fresh status.\n{}\n{}",
            bounded(&out),
            bounded(&err)
        ),
        Err(e) => format!("No supported action completed: {e}. Check again."),
    }
}
fn bounded(s: &str) -> String {
    s.chars().take(2048).collect()
}
