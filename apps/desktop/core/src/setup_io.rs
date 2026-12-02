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
                return report;
            }
        };
        let cli = if left().is_zero() {
            Err(crate::runner::RunError::Timeout { after: budget })
        } else {
            runner.version(Duration::from_secs(5).min(left()))
        };
        // Only a confirmed compatible CLI may read any subsequent checks.
        let cli = match cli {
            Ok(version) if setup::supported_cli(&version) => version,
            Ok(version) => {
                return setup::derive(
                    Ok(&version),
                    None,
                    None,
                    None,
                    &[],
                    setup::Platform::current(),
                );
            }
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
                return report;
            }
        };
        let compatible = crate::source::doctor_options(&runner, Duration::from_secs(5).min(left()))
            .map_err(|reason| (setup::Status::Unknown, reason))
            .and_then(|options| match options.missing_setup_option() {
                None => Ok(()),
                Some(flag) => Err((setup::Status::VersionMismatch, format!("Hack {cli} does not support doctor {flag}. Select or update the CLI for this app."))),
            });
        if let Err((status, reason)) = compatible {
            let mut report = setup::derive(
                Err(&reason),
                None,
                None,
                None,
                &[],
                setup::Platform::current(),
            );
            report.cards[0].status = status;
            report.cards[0].detail.clone_from(&reason);
            report.cards[0].checks.push(setup::Check {
                id: "install-capabilities".into(),
                status,
                detail: reason,
            });
            report.force_cli_gate = status == setup::Status::VersionMismatch;
            return report;
        }
        let install_checks = crate::source::read_doctor_report(
            &runner,
            &["doctor", "--install-checks", "--json"],
            None,
            Duration::from_secs(8).min(left()),
        );
        if scope == CheckScope::Cli {
            let mut report =
                setup::derive(Ok(&cli), None, None, None, &[], setup::Platform::current());
            setup::add_install_checks(&mut report, install_checks);
            report.cli_program = selected.ok();
            report.context = context.ok();
            return report;
        }
        let daemon = if left().is_zero() {
            None
        } else {
            crate::source::read_daemon_status(&runner, Duration::from_secs(5).min(left())).ok()
        };
        // CLI projects writes the registry even with --no-daemon. Until R18,
        // only a matching daemon snapshot is allowed, including during setup.
        let client = self.effective_daemon(daemon.as_ref());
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
        let runs = if check_projects {
            let mut targets = projects
                .as_ref()
                .map(DoctorTarget::from_projects)
                .unwrap_or_default();
            match scope {
                CheckScope::Docker => targets.clear(),
                CheckScope::Network => targets.retain(|target| target.native),
                _ => {}
            }
            // Machine routing/trust describe Compose. Project observers choose
            // their own backend when the scope needs their Doctor evidence.
            let observer = LiveSource::new(
                runner.clone().with_env("HACK_RUNTIME_BACKEND", "compose"),
                None,
            );
            observer.doctor_runs_within(
                &targets,
                Duration::from_secs(90).min(left()),
                Duration::from_secs(60),
            )
        } else {
            Vec::new()
        };
        let mut report = setup::derive(
            Ok(&cli),
            projects.as_ref(),
            socket.as_ref().map(|d| d.version.as_str()),
            daemon.as_ref(),
            &runs,
            setup::Platform::current(),
        );
        report.cli_program = selected.ok();
        report.context = context.ok();
        setup::add_install_checks(&mut report, install_checks);
        setup::qualify_login(&mut report, daemon.as_ref());
        // A hackd at another version that another install's CLI also uses
        // (they share this home): never offer to restart it, which would
        // replace that install's daemon. Same rule as the project list.
        if let (Some(running), Some(client)) = (&socket, &client)
            && running.version != cli
            && let Some(other) = self.install_sharing(&runner, client.socket())
        {
            setup::mark_shared_home(&mut report, &running.version, &cli, &other);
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
