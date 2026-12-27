//! Read-only Native admission diagnostics. Reuse the upgrade audit's
//! project checks. A missing runtime cannot certify start readiness.
mod external;
mod findings;
use crate::{
    cli::Invocation,
    config::{self, Engine, legacy::Family},
    native::{
        self,
        preflight::{self, Assessment, Issue},
    },
    output,
    process::{QuitSignals, bounded_read, interrupted_exit},
    project::Project,
    standard,
};
use findings::Finding;
use hack_runtime_core::provider::setup::{self, InstallationState as State};
use serde::Serialize;
use serde_json::json;
use std::time::Duration;
use std::{io, path::Path, process::ExitCode};

const SETUP: &str = "Select Native (preview) on an Apple Silicon Mac to check its runtime setup.";
pub(super) const DIRECT_SETUP: &str =
    "Nothing to set up. A Direct VM prepares its own home on the first hack up.";
const DIRECT_SETUP_CODE: &str = "direct_setup_not_required";
const CONSENT: &str = "Native shares the whole project directory with its VM, including ignored files, and needs your consent first.";
const GRANT: &str = r#"Set HACK_NATIVE_SHARED_SOURCE=1, or "sharedSource": true in the native machine settings for this project."#;

pub(super) fn run(
    cmd: &Invocation,
    exe: &Path,
    selected: Option<Engine>,
) -> Option<io::Result<ExitCode>> {
    let json = cmd.flag("json");
    let usage = |message| Some(output::usage(json, "doctor", message));
    if !cmd.only(&[
        "native-preflight",
        "path",
        "profile",
        "json",
        "no-interactive",
    ]) {
        return usage(
            "--native-preflight accepts only --path, --profile and --json; it changes nothing and runs no other check.",
        );
    }
    let start = Project::input_start(cmd)?.canonicalize().ok()?;
    let project = match config::legacy::discover(&start)? {
        Family::Absent => {
            return usage(
                "Native preflight checks one project. Run it inside a project or pass --path <project root>.",
            );
        }
        Family::Native | Family::Conflict => {
            return usage(
                "Native preflight covers Compose-file projects. This project has native project inputs (a native project file or an adopted Compose file), which take another admission path; check a native project file with hack config validate.",
            );
        }
        Family::Compose(project) => project,
    };
    let engine = if let Some(value) = selected {
        value
    } else if standard::identity().is_some() {
        Engine::Native
    } else {
        let doc = crate::compose::Compose::settings(&project, &start)?;
        config::selected_engine(Some((&doc, &project.root)))?
    };
    let Assessment::Compose(counts) =
        preflight::inspect_selected(&project.root, &project.dir, cmd.value("profile"))?
    else {
        return None;
    };
    if counts.blockers != counts.issues.len() {
        return None;
    }
    let mut blockers = counts
        .issues
        .iter()
        .map(Finding::from_issue)
        .collect::<Option<Vec<_>>>()?;
    let file = project
        .dir
        .strip_prefix(&project.root)
        .ok()?
        .join("docker-compose.yml");
    let file = file.to_str()?;
    let mut warnings = counts
        .notices
        .iter()
        .map(|notice| Finding::notice(notice, file))
        .collect::<Vec<_>>();
    let selection = engine == Engine::Native;
    let direct = selection && native::direct::host::without_pool(exe);
    let mut setup = Setup {
        state: State::Unavailable,
        installation_state: None,
        code: if direct {
            DIRECT_SETUP_CODE
        } else {
            "native_selection_unavailable"
        },
        fix: if direct { DIRECT_SETUP } else { SETUP }.into(),
    };
    let mut review = if direct {
        Review::Direct
    } else if selection {
        Review::Incomplete
    } else {
        Review::Unselected
    };
    let runtime_findings;
    let changed = || {
        Some(output::failure(
            json,
            "E_CONFIG_INVALID",
            "The project changed during Native preflight. Run the check again.",
        ))
    };
    // The runtime review inspects the pool's setup, which a Direct host lacks
    // even when its own bundled runtime is selected by path.
    if selection
        && !direct
        && let Some(binary) = native::observation_binary(exe)
    {
        native::standard_transport()?;
        let quit = QuitSignals::listen().ok()?;
        if native::bundled(exe).as_ref() == Some(&binary) {
            let pin = native::RuntimeFile::open(&binary)?;
            let home = native::selected_home()?;
            let path = home.clone();
            let inspection = bounded_read(&quit.status, Duration::from_secs(30), move || {
                setup::inspect_home(&path)
            });
            if let Some(code) = interrupted_exit(&quit.status) {
                return Some(Ok(code));
            }
            let inspected = inspection?.ok()?;
            pin.check(&binary)?;
            runtime_findings = if counts.issues.contains(&Issue::ComposeFile) {
                review = Review::Unselected;
                Vec::new()
            } else if matches!(
                inspected.state,
                State::Ready | State::NotSetUp | State::PartialResumable | State::UpgradeAvailable
            ) && !crate::inputs::absent(&home)
            {
                let input = project.clone();
                let expected = counts.compose_digest.clone()?;
                let profile = cmd.value("profile").map(str::to_string);
                let state = inspected.state;
                let result = bounded_read(&quit.status, Duration::from_secs(30), move || {
                    let findings =
                        preflight::runtime::review(&input, &home, &expected, profile.as_deref())?;
                    (setup::inspect_home(&home).ok()?.state == state).then_some(findings)
                });
                if let Some(code) = interrupted_exit(&quit.status) {
                    return Some(Ok(code));
                }
                let findings = result??;
                pin.check(&binary)?;
                let Assessment::Compose(again) =
                    preflight::inspect_selected(&project.root, &project.dir, cmd.value("profile"))?
                else {
                    return None;
                };
                if again != counts {
                    return None;
                }
                review = Review::Completed;
                findings
            } else if inspected.state == State::Ready {
                return None;
            } else {
                review = Review::Setup;
                Vec::new()
            };
            setup = Setup {
                state: inspected.state,
                installation_state: Some(inspected.installation_state),
                code: inspected.code,
                fix: native::setup_guidance(exe, inspected.state)?,
            };
        } else {
            // Only a caller-selected helper can speak for a custom install.
            // Decline richer projects before the first subprocess request.
            if Path::new(crate::settings::var("HACK_NATIVE_BINARY")?.trim()) != binary {
                return None;
            }
            let digest = counts.compose_digest.as_deref()?;
            let selected = || preflight::runtime::input(&project, digest, cmd.value("profile"));
            let input = selected()?;
            let runtime = native::inventory::Runtime::select(exe, &quit.status)?;
            let unchanged = || {
                project.unchanged()
                    && selected().as_ref() == Some(&input)
                    && matches!(preflight::inspect_selected(&project.root,&project.dir,cmd.value("profile")),Some(Assessment::Compose(again)) if again==counts)
            };
            (setup, review, runtime_findings) =
                external::inspect(&runtime, exe, &project, &input, digest, unchanged);
            if let Some(code) = interrupted_exit(&quit.status) {
                return Some(Ok(code));
            }
            if !unchanged() {
                return changed();
            }
        }
        for issue in &runtime_findings {
            use preflight::runtime::RuntimeFinding;
            match issue {
                RuntimeFinding::Privileged { service, field } => blockers.push(Finding{
                    gate:"runtime",code:"privileged_service",severity:"blocker",
                    service:Some(service),field:Some(field),
                    message:"The service asks for privileged mode.".into(),
                    fix:"Remove privileged. Use cap_add for the specific capability if native allows it.".into(),
                }),
                RuntimeFinding::PrivateRestart { service, field, policy } => warnings.push(Finding{
                    gate:"cli",code:"restart_policy_not_applied",severity:"warning",
                    service:Some(service),field:Some(field),
                    message:format!("Service {service}: restart: {policy} is not applied, because the service receives private values that native delivers once per container start. If it crashes it stays stopped until you run hack restart, which restarts the whole project with a fresh delivery."),
                    fix:"Nothing to do to start. If the service stops, run hack restart (native restarts the whole project; service names are not accepted). Automatic restart with a fresh delivery is planned.".into(),
                }),
            }
        }
        if setup.state != State::Ready {
            // Settings and Compose parse errors precede the setup blocker.
            let pos = counts
                .issues
                .iter()
                .take_while(|i| {
                    matches!(
                        i,
                        Issue::ProjectConfig
                            | Issue::ComposeFile
                            | Issue::MissingFile { .. }
                            | Issue::NonScalar(_)
                            | Issue::FileSyntax(_)
                            | Issue::Duplicate(_)
                    )
                })
                .count();
            blockers.insert(
                pos,
                Finding {
                    severity: "blocker",
                    gate: "cli",
                    code: "native_runtime_setup",
                    message: format!("Native runtime setup: {}.", setup.label()?),
                    fix: setup.fix.clone(),
                    field: None,
                    service: None,
                },
            );
        }
    }
    if !project.unchanged() {
        return changed();
    }
    Some(report(
        json,
        file,
        &setup,
        review,
        &blockers,
        &warnings,
        counts.consent != 0,
    ))
}

/// One blocker from the file checks, without the preflight's fix. Some fixes
/// apply only to the shared pool.
pub(super) struct Refusal {
    pub code: &'static str,
    pub service: Option<String>,
    pub message: String,
}

/// The same file checks for the ordinary report on a Direct host. The count
/// covers blockers that have no public description.
pub(super) fn refusals(project: &Project) -> Option<(Vec<Refusal>, usize)> {
    let Assessment::Compose(counts) =
        // The runtime validates every declaration, so no profile is left out.
        preflight::inspect_selected(&project.root, &project.dir, Some("*"))?
    else {
        return None;
    };
    let named = counts
        .issues
        .iter()
        // The preflight's JSON escapes any name. Text output must not get one
        // that the project format does not allow. This message embeds its name.
        .filter(|issue| !matches!(issue, Issue::Duplicate(name) if !native::service_name(name)))
        .filter_map(Finding::from_issue)
        .filter(|finding| finding.service.is_none_or(native::service_name))
        .map(|finding| Refusal {
            code: finding.code,
            service: finding.service.map(str::to_owned),
            message: finding.message,
        })
        .collect::<Vec<_>>();
    let unnamed = counts.blockers.saturating_sub(named.len());
    Some((named, unnamed))
}

#[derive(Serialize)]
struct Setup {
    state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    installation_state: Option<State>,
    code: &'static str,
    fix: String,
}

impl Setup {
    fn label(&self) -> Option<String> {
        if self.code == DIRECT_SETUP_CODE {
            return Some("not required".into());
        }
        Some(
            serde_json::to_value(self.state)
                .ok()?
                .as_str()?
                .replace('_', " "),
        )
    }
}

enum Review {
    Completed,
    Unavailable,
    NoStart,
    Incomplete,
    Direct,
    Unselected,
    Setup,
}

impl Review {
    fn document(&self) -> serde_json::Value {
        match self {
            Self::Completed => json!({"status":"completed"}),
            Self::Unavailable => json!({"status":"unavailable"}),
            Self::NoStart => {
                json!({"status":"unavailable","code":"native_start_review_unavailable"})
            }
            Self::Incomplete => json!({"status":"skipped","code":"native_selection_incomplete"}),
            Self::Direct => json!({"status":"skipped","code":"direct_review_unavailable"}),
            Self::Setup => json!({"status":"skipped","code":"native_setup_incomplete"}),
            Self::Unselected => json!({"status":"skipped"}),
        }
    }
    fn message(&self) -> &'static str {
        match self {
            Self::Completed => "Runtime review: completed.",
            Self::Unavailable => {
                "Runtime review: unavailable; the selected native runtime did not return a review. Only the CLI's own checks ran."
            }
            Self::NoStart => {
                "Runtime review: unavailable; update the selected native runtime to include start-admission checks. Only the CLI's own checks ran."
            }
            Self::Incomplete => {
                "Runtime review skipped. Install Hack with its bundled native runtime on Apple Silicon macOS for the full review."
            }
            Self::Direct => {
                "Runtime review: skipped. A Direct VM on this host has no separate review yet. Only the CLI's own checks ran. hack up checks the rest, and refuses an unsupported project before it starts a VM."
            }
            Self::Setup => {
                "Runtime review: skipped, because native setup is not complete. Only the CLI's own checks ran. Not checked: the runtime's review of each service (mount sources, healthchecks and route probes, restart policies, platforms, privileges, devices and capabilities), private environment delivery, and route admission. Finish setup and run the preflight again."
            }
            Self::Unselected => {
                "Runtime review: skipped, because no native runtime is selected. Select Native (preview) to run the full review."
            }
        }
    }
}

fn report(
    json: bool,
    file: &str,
    setup: &Setup,
    review: Review,
    blockers: &[Finding<'_>],
    warnings: &[Finding<'_>],
    consent: bool,
) -> io::Result<ExitCode> {
    let ready = matches!(review, Review::Completed)
        && setup.state == State::Ready
        && blockers.is_empty()
        && !consent;
    let grant = consent.then(|| Finding {
        code: "shared_source_grant_required",
        severity: "consent",
        gate: "cli",
        service: None,
        field: None,
        message: CONSENT.into(),
        fix: GRANT.into(),
    });
    if json {
        output::result(json!({
            "report_version":2, "backend":"native", "compose_file":file,
            "ready":ready, "runtime_setup":setup, "runtime_review":review.document(),
            "consent_needed":grant.as_slice(), "blockers":blockers, "warnings":warnings
        }))?;
    } else {
        let state = setup
            .label()
            .ok_or_else(|| io::Error::other("Cannot display runtime setup"))?;
        let mut text = format!(
            "Native preflight for {file}\nRuntime setup: {state}. {}\n{}\n\n",
            setup.fix,
            review.message()
        );
        if ready {
            text.push_str("No blockers. Native up should admit this project.\n");
        } else if blockers.is_empty() {
            text.push_str("No blockers found by the checks that ran.\n");
        } else {
            let count = blockers.len();
            let suffix = if count == 1 { "" } else { "s" };
            text.push_str(&format!("{count} blocker{suffix}: native up will refuse this project until these are fixed.\n"));
            for finding in blockers {
                text.push_str(&finding.print());
            }
        }
        if let Some(grant) = grant {
            text.push_str("\nConsent needed before native start:\n");
            text.push_str(&grant.print());
        }
        if !warnings.is_empty() {
            let count = warnings.len();
            let suffix = if count == 1 { "" } else { "s" };
            text.push_str(&format!(
                "\n{count} note{suffix}: native starts, with these differences from Compose.\n"
            ));
            for warning in warnings {
                text.push_str(&warning.print());
            }
        }
        output::text(&text)?;
    }
    Ok(if consent || !blockers.is_empty() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}
