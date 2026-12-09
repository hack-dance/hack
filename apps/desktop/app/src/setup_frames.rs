//! Mock observations for capturing setup screens with the native renderer.

use std::time::Instant;

use hack_desktop_core::cli_choice::{Channel, Install};
use hack_desktop_core::execution::ExecutionContext;
use hack_desktop_core::setup::{Report, Status};
use hack_desktop_core::setup_fixtures;
use hack_desktop_core::terminal::CommandExit;

use crate::setup_flow::{RunOutcome, Screen, Step, StepState};
use crate::view::HackApp;

#[derive(Default)]
pub(crate) struct Overlay {
    pub alternate_cli: Option<(Install, &'static str)>,
    pub state: Option<StepState>,
    pub copy: Option<(&'static str, Option<&'static str>)>,
    pub dns: Option<usize>,
    pub meta: Option<&'static str>,
}

pub(crate) const NAMES: [&str; 27] = [
    "h01-welcome",
    "h02-cli-wrong-version",
    "h03-step-checking",
    "h04-hackd-needs-action",
    "h05-hackd-running",
    "h06-hackd-passed",
    "h07-docker-missing",
    "h08-dns-needs-action",
    "h09-dns-details",
    "h10-dns-password",
    "h11-dns-failed",
    "h12-dns-succeeded",
    "h13-drawer-closed-last-run",
    "h14-https-skipped",
    "h15-login-optional",
    "h16-all-done",
    "h21-no-permission",
    "h23-check-unknown",
    "h24-not-connected",
    "h26-cli-missing-doctor-flag",
    "h27-native-runtime",
    "h28-start-orbstack",
    "h29-refused-docker",
    "h30-dns-missing-and-project-not-checked",
    "h31-login-ready",
    "h32-login-blocked",
    "h33-login-preflight-refused",
];

pub(crate) fn load(app: &mut HackApp, name: &str) {
    let mut report = setup_fixtures::load("ready").expect("ready fixture");
    let partial = setup_fixtures::load("partial").expect("partial fixture");
    let target = match &name[..3] {
        "h01" => {
            app.show_setup_now(report);
            return;
        }
        "h02" | "h26" => Step::Cli,
        "h03" | "h04" | "h05" | "h06" | "h23" => Step::Daemon,
        "h07" | "h27" | "h28" | "h29" => Step::Docker,
        "h08" | "h09" | "h10" | "h11" | "h12" | "h13" | "h21" => Step::Domains,
        "h14" => Step::Https,
        "h30" => Step::Domains,
        "h15" | "h16" | "h31" | "h32" | "h33" => Step::Login,
        "h24" => return,
        _ => unreachable!("unsupported setup frame"),
    };
    let mut overlay = Overlay::default();
    match &name[..3] {
        "h02" => {
            report.cli_version = Some("4.3.1".into());
            let cli = card(&mut report, Step::Cli);
            cli.status = Status::VersionMismatch;
            cli.detail = "Hack 4.3.1 is installed. This app needs Hack 5.".into();
            report.force_cli_gate = true;
            overlay.alternate_cli = Some((
                Install {
                    name: "hack-next".into(),
                    channel: Channel::Prerelease,
                    path: "/work/user/.hack-next/bin/hack-next".into(),
                },
                "5.0.0-next.24",
            ));
            overlay.copy = Some((
                "Hack 4.3.1 is installed. This app needs Hack 5.",
                Some("Found hack-next 5.0.0-next.24. It runs beside 4.3.1 and keeps its own home."),
            ));
        }
        "h26" => {
            report.cli_version = Some("5.0.0-next.16".into());
            let cli = card(&mut report, Step::Cli);
            cli.status = Status::VersionMismatch;
            cli.detail = "Hack 5.0.0-next.16 does not support doctor --browser-url. Select or update the CLI for this app.".into();
            report.force_cli_gate = true;
            overlay.alternate_cli = Some((
                Install {
                    name: "hack".into(),
                    channel: Channel::Stable,
                    path: "/opt/hack/bin/hack".into(),
                },
                "5.0.0",
            ));
        }
        "h27" => {
            use hack_desktop_core::{
                doctor::DoctorRun,
                models::{DoctorCheck, DoctorReport},
                setup,
            };
            let machine = DoctorRun::machine(Ok(DoctorReport {
                checks: vec![DoctorCheck {
                    id: "native runtime setup".into(),
                    status: "warn".into(),
                    detail: "Native runtime is not set up; run hack native setup.".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }));
            report = setup::derive(
                Ok("5.0.0-next.30"),
                Some(&Default::default()),
                None,
                None,
                &[machine],
                setup::Platform::Mac,
            );
            report.cli_program = Some("/work/user/.hack-next/bin/hack-next".into());
        }
        "h04" | "h05" => report = partial,
        "h28" | "h29" => {
            use hack_desktop_core::{docker_engine::Engine, setup::Remedy};
            let docker = card(&mut report, Step::Docker);
            docker.remedy = Remedy::DockerEngines(vec![Engine::OrbStack]);
            let refused = name.starts_with("h29");
            docker.status = if refused {
                Status::Unknown
            } else {
                Status::NeedsAttention
            };
            docker.detail = if refused {
                "Found Docker at /usr/local/bin/docker but didn’t run it because the code signature does not match the expected Developer ID. Restore the signed installation from the publisher and check again."
            } else { "Docker not reachable; Compose projects only. The local engine is stopped." }.into();
        }
        "h07" => {
            card(&mut report, Step::Docker).status = Status::NeedsAttention;
            card(&mut report, Step::Docker).remedy =
                hack_desktop_core::setup::Remedy::DockerEngines(Vec::new());
            overlay.state = Some(StepState::Failed);
            overlay.meta = Some("Not installed");
            overlay.copy = Some((
                "Docker isn’t installed on this Mac.",
                Some("Choose an engine, start it, then return to Setup to check again."),
            ));
        }
        "h08" | "h09" | "h10" | "h11" | "h13" | "h21" => {
            card(&mut report, Step::Domains).status = Status::NeedsAttention;
            overlay.dns = Some(5);
            overlay.copy = match &name[..3] {
                "h08" | "h09" => Some((
                    "5 of 8 DNS pieces are set up.",
                    Some("*.hack.gy and *.hack.local don’t open yet."),
                )),
                "h21" => Some((
                    "This Mac account can’t make admin changes.",
                    Some("Ask an admin to run this command, or sign in as one."),
                )),
                _ => None,
            };
        }
        "h30" => {
            use hack_desktop_core::{
                doctor::DoctorRun,
                models::{DoctorCheck, DoctorReport, ProjectRow, ProjectsPayload},
                setup,
            };
            let check = |id: &str, status: &str, detail: &str| DoctorCheck {
                id: id.into(),
                status: status.into(),
                detail: detail.into(),
                ..Default::default()
            };
            let mut checks = vec![
                check("dnsmasq:53", "ok", "dnsmasq answers on 127.0.0.1:53"),
                check("coredns forwarding", "ok", "forwards to the host resolver"),
            ];
            for d in ["hack", "hack.gy", "hack.local"] {
                checks.push(if d == "hack.local" {
                    check(
                        &format!("resolver:{d}"),
                        "error",
                        "/etc/resolver/hack.local is missing",
                    )
                } else {
                    check(&format!("resolver:{d}"), "ok", "present")
                });
                checks.push(check(&format!("dnsmasq.conf:{d}"), "ok", "present"));
            }
            let machine = DoctorRun::machine(Ok(DoctorReport {
                checks,
                ..Default::default()
            }));
            let projects = ProjectsPayload {
                projects: vec![ProjectRow {
                    name: "shop".into(),
                    dev_host: Some("shop.example.test".into()),
                    ..ProjectRow::default()
                }],
                ..ProjectsPayload::default()
            };
            let derived = setup::derive(
                Ok("5.0.0"),
                Some(&projects),
                None,
                None,
                &[machine],
                setup::Platform::Mac,
            );
            *card(&mut report, Step::Domains) = derived
                .cards
                .iter()
                .find(|c| c.id == Step::Domains.id())
                .expect("routing card")
                .clone();
        }
        "h31" | "h32" | "h33" => {
            let login = card(&mut report, Step::Login);
            login.status = Status::NeedsAttention;
            login.remedy = hack_desktop_core::setup::Remedy::Run(
                hack_desktop_core::setup::SafeAction::InstallDaemon,
            );
            login.detail = "hackd is running; the login service is not installed.".into();
        }
        "h12" => {
            overlay.dns = Some(8);
            overlay.copy = Some(("All 8 DNS pieces are set up.", None));
        }
        "h14" | "h15" => {
            card(&mut report, Step::Https).status = Status::NeedsAttention;
            app.setup.skipped.insert(Step::Https.id().into());
            if name.starts_with("h15") {
                *card(&mut report, Step::Login) = Step::Login.card(&partial).unwrap().clone();
            }
        }
        "h16" => {
            card(&mut report, Step::Login).status = Status::NeedsAttention;
            app.setup.skipped.insert(Step::Login.id().into());
        }
        "h23" => {
            let daemon = card(&mut report, Step::Daemon);
            daemon.status = Status::Unknown;
            daemon.detail =
                "hack daemon status --json\nTimed out after 5 s\nSocket did not answer".into();
            overlay.copy = Some((
                "Couldn’t check the Hack service.",
                Some("The check timed out after 5 seconds."),
            ));
        }
        _ => {}
    }
    if matches!(
        &name[..3],
        "h04" | "h08" | "h09" | "h14" | "h30" | "h31" | "h32" | "h33"
    ) {
        // Exercise the live Run control against a harmless checked executable.
        // The source itself still supplies only synthetic setup observations.
        report.cli_program = Some("/usr/bin/true".into());
        report.context = Some(
            ExecutionContext::from_values(&[("HOME".into(), "/".into())])
                .expect("fixture execution context"),
        );
        app.live = true;
    }
    if name.starts_with("h32") {
        // This Hack home does not own the login service: Run is disabled
        // and says why.
        report.context = ExecutionContext::from_values(&[
            ("HOME".into(), "/work/user".into()),
            ("HACK_HOME".into(), "/work/other-home".into()),
        ])
        .ok();
    }
    app.show_setup_now(report);
    for step in Step::ALL.into_iter().take(target.index() + 1) {
        app.setup_flow.enter(Screen::Step(step));
    }
    match &name[..3] {
        "h03" => {
            app.setup.begin();
        }
        "h05" => app.setup.action_busy = true,
        "h06" | "h12" => app.setup_flow.advance_at = Some(Instant::now()),
        "h09" | "h21" | "h23" | "h30" => app.setup_flow.details_open = true,
        "h33" => {
            app.setup_flow.terminal_notice = Some(
                "Did not run hack daemon install: The checked daemon uses a different or isolated Hack home; no install was attempted".into(),
            );
        }
        "h10" => overlay.state = Some(StepState::Password),
        "h16" => app.setup_flow.enter(Screen::Done),
        _ => {}
    }
    if name.starts_with("h21") {
        overlay.meta = Some("Needs admin");
        app.setup.result = Some(
            "sudo refused administrator access.\nhack global install exited with code 1.".into(),
        );
    }
    if matches!(&name[..3], "h11" | "h13" | "h21") {
        app.setup_flow.outcome = Some(RunOutcome {
            step: target,
            exit: CommandExit::Code(1),
            diagnosis: Some("Another app is using port 53. Stop it, then try again.".into()),
        });
    }
    app.setup_flow.fixture = Some(overlay);
}

fn card(report: &mut Report, step: Step) -> &mut hack_desktop_core::setup::Card {
    report
        .cards
        .iter_mut()
        .find(|card| card.id == step.id())
        .expect("fixture step")
}

pub(crate) fn dns_pieces() -> impl Iterator<Item = (&'static str, &'static str)> {
    [
        ("Local DNS server answers", "dnsmasq:53"),
        ("Containers can find project names", "coredns forwarding"),
        ("Mac sends *.hack to Hack", "resolver:hack"),
        ("Hack answers for *.hack", "dnsmasq.conf:hack"),
        ("Mac sends *.hack.gy to Hack", "resolver:hack.gy"),
        ("Hack answers for *.hack.gy", "dnsmasq.conf:hack.gy"),
        ("Mac sends *.hack.local to Hack", "resolver:hack.local"),
        ("Hack answers for *.hack.local", "dnsmasq.conf:hack.local"),
    ]
    .into_iter()
}
