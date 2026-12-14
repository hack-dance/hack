//! Native screenshots of the shared control and drawer with harmless PTY fixtures.
use crate::setup_frames::MacDns;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{Bounds, HeadlessAppContext, WindowBounds, WindowOptions, size};
use hack_desktop_core::fixtures::Fixture;
use hack_desktop_core::setup_fixtures;

use super::*;
use crate::setup_flow::{RunOutcome, Screen, Step};

const FRAMES: [&str; 8] = [
    "h05-hackd-running",
    "h08-dns-needs-action",
    "h10-dns-password",
    "h11-dns-failed",
    "h12-dns-succeeded",
    "h13-drawer-closed-last-run",
    "h26-drawer-menu",
    "h13-successful-run-history",
];

pub(crate) fn capture(dir: &Path, cx: &mut HeadlessAppContext) {
    std::fs::create_dir_all(dir).expect("create command screenshot directory");
    for (mode, theme) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
        cx.update(|cx| Theme::change(mode, None, cx));
        for (index, frame) in FRAMES.into_iter().enumerate() {
            let options = WindowOptions {
                focus: false,
                show: false,
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Default::default(),
                    size: size(px(1280.), px(800.)),
                })),
                ..crate::window_options()
            };
            let (handle, app) = cx
                .update(|cx| {
                    gpui_kit::open_window(options, cx, |window, cx| {
                        cx.new(|cx| fixture(index, window, cx))
                    })
                })
                .expect("open command screenshot window");
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .expect("draw command");
            wait_for_frame(index, &app, cx);
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| {
                    if matches!(index, 5 | 7) {
                        app.close_command_drawer(cx);
                    }
                    if index == 6 {
                        app.panels.command.menu = true;
                        cx.notify();
                    }
                });
                window.render_frame(cx);
                window.render_frame(cx);
            })
            .expect("draw finished command screenshot");
            cx.capture_screenshot(handle)
                .expect("capture command screenshot")
                .save(dir.join(format!("{frame}-{theme}.png")))
                .expect("write command screenshot");
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| app.reset_command_drawer(window, cx));
                window.remove_window();
            })
            .expect("close screenshot window");
        }
    }
}

fn fixture(index: usize, window: &mut Window, cx: &mut Context<HackApp>) -> HackApp {
    let mut app = HackApp::new(crate::source_for(Some(Fixture::Empty)), false, window, cx);
    app.use_default_terminal_look();
    let daemon = index == 0;
    let step = if daemon { Step::Daemon } else { Step::Domains };
    let id = step.id();
    let mut report =
        setup_fixtures::load(if daemon { "partial" } else { "ready" }).expect("setup fixture");
    report.cli_program = Some(crate::setup_frames::FIXTURE_CLI.into());
    let card = report
        .cards
        .iter_mut()
        .find(|card| card.id == id)
        .expect("fixture card");
    if !daemon {
        *card = match index {
            3 | 5 => MacDns::PortInUse,
            _ => MacDns::NeedsSetup,
        }
        .card();
        card.title = "Set up local domains".into();
    }
    app.show_setup_now(report);
    for visited in Step::ALL.into_iter().take(step.index() + 1) {
        app.setup_flow.enter(Screen::Step(visited));
    }
    if index == 1 {
        // Use checked fixture props to render the enabled control. No action is clicked.
        app.live = true;
        return app;
    }
    let script = match index {
        0 => {
            "printf '%s\\n' 'Starting hackd 5.0.0…' 'Waiting for hackd to answer'; IFS= read -r unused"
        }
        2 | 6 => {
            "printf '%s\\n' 'Installing local DNS and routing for *.hack'; /bin/stty -echo; printf '%s' '[sudo] password for alex: '; IFS= read -r unused"
        }
        3 | 5 => {
            "printf '%s\\n' 'Installing local DNS and routing for *.hack' 'error Port 53 is already used by another app.' 'hint Stop the other app, then try again.'; exit 1"
        }
        4 | 7 => {
            "printf '%s\\n' 'Installing local DNS and routing for *.hack' 'Local domains ready.'"
        }
        _ => unreachable!(),
    };
    let props = CommandControl {
        id: crate::setup_command::control_id(step),
        label: if daemon {
            "hack daemon start"
        } else {
            "hack global install"
        }
        .into(),
        title: "Terminal".into(),
        availability: CommandAvailability::Ready(CommandSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
        }),
        size: CommandControlSize::Standard,
        cwd: None,
        expects_password: !daemon,
    };
    app.live = true;
    assert!(app.run_drawer_command(
        props,
        move |app, completion, cx| {
            app.setup_flow.outcome = Some(RunOutcome {
                step,
                exit: completion.exit.clone(),
                diagnosis: completion.diagnosis,
            });
            if matches!(index, 4 | 7) && completion.exit == CommandExit::Code(0) {
                let mut checked = app.setup.report.clone();
                let card = checked
                    .cards
                    .iter_mut()
                    .find(|card| card.id == id)
                    .expect("fixture card");
                *card = MacDns::Ready.card();
                // Deliver a synthetic fresh check through the actual Setup
                // completion path used by the command control.
                let generation = app.setup.begin();
                app.setup_command_check = Some((completion.run, step));
                app.setup_checked(generation, checked, cx);
            }
        },
        window,
        cx
    ));
    app
}

fn settle(app: &mut HackApp, cx: &mut Context<HackApp>) {
    if let Some(view) = app
        .panels
        .command
        .session
        .as_ref()
        .and_then(|p| p.read(cx).active())
        .cloned()
    {
        view.update(cx, |term, cx| {
            term.settle(Duration::from_millis(100), Duration::from_secs(2), cx)
        });
    }
}

fn wait_for_frame(index: usize, app: &Entity<HackApp>, cx: &mut HeadlessAppContext) {
    if index == 1 {
        return;
    }
    wait_for_command(app, cx, FRAMES[index], |drawer, run, cx| match index {
        0 => drawer
            .session
            .as_ref()
            .and_then(|panel| panel.read(cx).active())
            .and_then(|term| term.read(cx).output_text())
            .is_some_and(|output| output.contains("Waiting for hackd to answer")),
        2 | 6 => run.waiting_for_password,
        _ => !run.running(),
    });
}

fn wait_for_command(
    app: &Entity<HackApp>,
    cx: &mut HeadlessAppContext,
    frame: &str,
    ready: impl Fn(&Drawer, &Run, &gpui_kit::App) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.update(|cx| app.update(cx, settle));
        if cx.update(|cx| {
            let drawer = &app.read(cx).panels.command;
            let run = drawer.last.as_ref().expect("command fixture run");
            ready(drawer, run, cx)
        }) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "fixture {frame} did not reach its state"
        );
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::setup_flow::StepState;
    use gpui_kit::AnyWindowHandle;
    use hack_desktop_core::setup::{Remedy, Status};
    use std::sync::Arc;

    pub(crate) fn open(index: usize) -> (HeadlessAppContext, AnyWindowHandle, Entity<HackApp>) {
        let (mut cx, window, app) = open_with(|window, cx| fixture(index, window, cx));
        wait_for_frame(index, &app, &mut cx);
        (cx, window, app)
    }

    fn open_with(
        make: impl FnOnce(&mut Window, &mut Context<HackApp>) -> HackApp,
    ) -> (HeadlessAppContext, AnyWindowHandle, Entity<HackApp>) {
        let mut cx = HeadlessAppContext::with_platform(
            Arc::new(gpui_kit::NoopTextSystem::new()),
            Arc::new(hack_desktop_ui::icons::Assets),
            || Ok(None),
        );
        cx.update(hack_desktop_ui::tokens::init);
        let (window, app) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        show: false,
                        focus: false,
                        ..WindowOptions::default()
                    },
                    cx,
                    |window, cx| cx.new(|cx| make(window, cx)),
                )
            })
            .unwrap();
        (cx, window, app)
    }

    pub(crate) fn assert_rendered_status(
        cx: &mut HeadlessAppContext,
        window: AnyWindowHandle,
        id: impl Into<gpui_kit::ElementId>,
        label: &str,
        summary: Option<&str>,
    ) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find(id).label(), Some(label));
            if let Some(summary) = summary {
                assert_eq!(window.find("setup-step-summary").label(), Some(summary));
            }
        })
        .unwrap();
    }

    #[test]
    fn the_wizard_shows_hackd_starting_until_the_off_card_is_rechecked() {
        let (mut cx, window, app) = open(0);
        cx.update(|cx| {
            let app = app.read(cx);
            assert_eq!(
                app.hackd_tone_from_snapshot(),
                Some(hack_desktop_core::machine::Tone::Ok)
            );
            let card = Step::Daemon.card(&app.setup.report).unwrap();
            assert_eq!(card.status, Status::NeedsAttention);
            assert_eq!(card.detail, "hackd is not running");
            assert_eq!(
                card.remedy,
                Remedy::Run(hack_desktop_core::setup::SafeAction::StartDaemon)
            );
        });
        assert_rendered_status(
            &mut cx,
            window,
            ("setup-progress", Step::Daemon.index()),
            "Hack service: Running",
            Some("Starting hackd…"),
        );
    }

    #[test]
    fn setup_examples_show_the_checked_platform_and_launcher() {
        for frame in ["h09", "h11", "h12", "h21", "h27", "h30", "h34"] {
            let (mut cx, window, app) = open_with(|window, cx| {
                let mut app =
                    HackApp::new(crate::source_for(Some(Fixture::Empty)), false, window, cx);
                crate::setup_frames::load(&mut app, frame);
                app
            });
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let app = app.read(cx);
                let report = &app.setup.report;
                if frame == "h27" {
                    let launcher = report.cli_program.as_deref().unwrap();
                    assert!(launcher.ends_with("/bin/hack-next"));
                    let runtime = Step::Docker.remedy_card(report).unwrap();
                    assert!(
                        runtime
                            .detail
                            .ends_with(&format!("{launcher} native setup."))
                    );
                    return;
                }
                assert!(report.cli_program.as_deref().unwrap().ends_with("/hack"));
                let dns = Step::Domains.card(report).unwrap();
                let checked: Vec<_> = dns.checks.iter().filter(|c| !c.not_checked).collect();
                assert_eq!(checked.len(), 8, "{frame}");
                let local_resolver = checked
                    .iter()
                    .find(|c| c.id.starts_with("resolver:") && c.id.ends_with(".local"))
                    .expect("default local resolver");
                assert!(checked.iter().all(|c| c.id != "linux dns route"));
                let port = checked.iter().find(|c| c.id == "dnsmasq:53").unwrap();
                if frame == "h11" {
                    assert_eq!(port.status, Status::NeedsAttention);
                } else {
                    assert_eq!(port.status, Status::Passed);
                }
                let passed = checked
                    .iter()
                    .filter(|c| c.status == Status::Passed)
                    .count();
                match frame {
                    "h12" => assert_eq!(passed, 8),
                    "h34" => {
                        assert_eq!(passed, 5);
                        assert_eq!(dns.status, Status::Unknown);
                        let note = window.find("setup-step-note");
                        let reason = note.label().unwrap();
                        assert!(reason.contains("writable by everyone (mode 777)"));
                        assert!(reason.contains("ls -ld"));
                        assert!(Step::Domains.remedy_card(report).is_none());
                        assert_eq!(
                            checked
                                .iter()
                                .filter(|check| {
                                    check.id.starts_with("dnsmasq.conf:")
                                        && check.status == Status::Unknown
                                        && check.detail.contains("writable by everyone (mode 777)")
                                })
                                .count(),
                            3
                        );
                    }
                    "h30" => {
                        assert_eq!(passed, 7);
                        assert_eq!(dns.checks.len() - checked.len(), 2);
                        assert_eq!(local_resolver.status, Status::NeedsAttention);
                        let domain = local_resolver.id.strip_prefix("resolver:").unwrap();
                        assert_eq!(
                            local_resolver.detail,
                            format!("/etc/resolver/{domain} is missing")
                        );
                        assert_eq!(
                            window.find("setup-step-note").label(),
                            Some(local_resolver.detail.as_str())
                        );
                    }
                    _ => assert_eq!(passed, 5),
                }
                if frame == "h21" {
                    assert_eq!(app.setup_step_state(Step::Domains), StepState::Failed);
                    let failure = app.setup_flow.outcome.as_ref().unwrap();
                    assert!(
                        failure
                            .diagnosis
                            .as_ref()
                            .unwrap()
                            .contains("Administrator")
                    );
                    assert_eq!(dns.status, Status::NeedsAttention);
                }
            })
            .unwrap();
        }
    }

    #[test]
    fn setup_run_opens_the_drawer_on_daemon_dns_and_skipped_https_screens() {
        for (frame, step, args) in [
            (
                "h04",
                Step::Daemon,
                &["daemon", "start", "--no-interactive"][..],
            ),
            ("h09", Step::Domains, &["global", "install"][..]),
            ("h14", Step::Https, &["global", "trust"][..]),
        ] {
            let (mut cx, window, app) = open_with(|window, cx| {
                let mut app =
                    HackApp::new(crate::source_for(Some(Fixture::Empty)), false, window, cx);
                crate::setup_frames::load(&mut app, frame);
                // This is the only setup-frame test that presses Run.
                app.setup.report.cli_program = Some("/usr/bin/true".into());
                app
            });
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click("run", cx);
            })
            .unwrap();
            cx.update(|cx| {
                let drawer = &app.read(cx).panels.command;
                assert!(drawer.visible(), "{frame} Run did not open the drawer");
                let run = drawer.last.as_ref().expect("Run started a command");
                assert_eq!(run.props.id, crate::setup_command::control_id(step));
                let bound_args = &run.spec.args;
                let command = bound_args.len() - args.len() - 1;
                assert_eq!(bound_args[command], "/usr/bin/true");
                assert_eq!(&bound_args[command + 1..], args);
            });
            wait_for_command(&app, &mut cx, frame, |_, run, _| !run.running());
            cx.update(|cx| {
                let drawer = &app.read(cx).panels.command;
                assert!(matches!(
                    drawer.last.as_ref().unwrap().phase,
                    Phase::Ended {
                        exit: CommandExit::Code(0),
                        ..
                    }
                ));
            });
        }
    }

    #[test]
    fn closing_hides_a_password_prompt_and_stop_releases_the_machine_gate() {
        let (mut cx, window, app) = open(2);
        cx.update(|cx| {
            app.update(cx, |app, cx| {
                let last = app.panels.command.last.as_ref().unwrap();
                assert!(last.waiting_for_password);
                assert_eq!(app.setup_step_state(Step::Domains), StepState::Password);
                app.skip_setup(Step::Domains, cx);
                assert_eq!(app.setup_flow.step(), Some(Step::Domains));
                app.close_command_drawer(cx);
                assert!(!app.panels.command.visible());
                assert_eq!(app.setup_step_state(Step::Domains), StepState::Running);
                assert!(app.machine.held_by(Holder::Command));
            })
        });
        cx.update_window(window, |_, window, cx| {
            app.update(cx, |app, cx| {
                assert!(app.toggle_command_drawer(window, cx));
                assert!(app.panels.command.visible());
                app.stop_drawer_command(cx);
            });
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let ended = cx.update(|cx| {
                app.update(cx, settle);
                !app.read(cx).machine.busy()
            });
            if ended {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Ctrl-C never stopped the fixture"
            );
        }
        cx.update(|cx| {
            let app = app.read(cx);
            let last = app.panels.command.last.as_ref().unwrap();
            assert!(app.panels.command.visible());
            assert!(matches!(
                last.phase,
                Phase::Ended {
                    exit: CommandExit::Signal(2) | CommandExit::Code(130),
                    ..
                }
            ));
        });
    }

    #[test]
    fn setup_keeps_the_failed_command_and_hint_when_the_drawer_closes() {
        let (mut cx, window, app) = open(5);
        cx.update_window(window, |_, window, cx| {
            assert!(app.read(cx).panels.command.visible());
            app.update(cx, |app, cx| app.close_command_drawer(cx));
            window.render_frame(cx);
            assert!(!app.read(cx).panels.command.visible());
            assert_eq!(
                window.find("setup-step-note").label(),
                Some("Port 53 is already used by another app. Stop the other app, then try again.")
            );
        })
        .unwrap();
    }

    #[test]
    fn fresh_success_closes_after_the_delay_and_nonzero_exit_stays_open() {
        let (mut cx, window, app) = open(4);
        cx.update(|cx| {
            let app = app.read(cx);
            assert!(matches!(
                app.panels.command.last.as_ref().unwrap().phase,
                Phase::Ended {
                    exit: CommandExit::Code(0),
                    check: Check::Closing,
                    ..
                }
            ));
        });
        cx.run_until_parked();
        cx.advance_clock(CLOSE_DELAY - Duration::from_millis(1));
        cx.run_until_parked();
        assert!(cx.update(|cx| app.read(cx).panels.command.visible()));
        cx.advance_clock(Duration::from_millis(2));
        cx.run_until_parked();
        assert!(!cx.update(|cx| app.read(cx).panels.command.visible()));
        cx.update_window(window, |_, window, cx| {
            app.update(cx, |app, cx| {
                let card = app
                    .setup
                    .report
                    .cards
                    .iter()
                    .find(|c| c.id == "routing")
                    .unwrap();
                assert_eq!(card.status, Status::Passed);
                let ui = app.ui(cx);
                assert!(render_history("setup:routing", app, &ui, cx).is_some());
                assert!(render_history("setup:trust", app, &ui, cx).is_none());
                app.show_command_output("setup:routing", window, cx);
                assert!(app.panels.command.visible());
                let terminal = app.panels.command.session.as_ref().unwrap().read(cx);
                let text = terminal.active().unwrap().read(cx).output_text().unwrap();
                assert!(text.contains("Local domains ready."));
            });
        })
        .unwrap();

        let (mut cx, _, app) = open(3);
        cx.update(|cx| {
            app.update(cx, |app, cx| {
                let run = app.panels.command.last.as_ref().unwrap();
                assert_eq!(app.setup_step_state(Step::Domains), StepState::Failed);
                let dns = Step::Domains.card(&app.setup.report).unwrap();
                assert!(dns.checks.iter().any(
                    |check| check.id == "dnsmasq:53" && check.status == Status::NeedsAttention
                ));
                assert!(matches!(
                    run.phase,
                    Phase::Ended {
                        exit: CommandExit::Code(1),
                        ..
                    }
                ));
                let hint =
                    "Port 53 is already used by another app. Stop the other app, then try again.";
                assert!(crate::setup_screen::shows_failure_note(
                    app,
                    &run.props.id,
                    hint
                ));
                assert!(!crate::setup_screen::shows_failure_note(
                    app,
                    "setup:trust",
                    hint
                ));
                assert!(!crate::setup_screen::shows_failure_note(
                    app,
                    &run.props.id,
                    "Different hint"
                ));
                let id = run.id;
                app.command_checked(id, Ok(()), cx);
                assert!(app.panels.command.visible());
                assert!(matches!(
                    app.panels.command.last.as_ref().unwrap().phase,
                    Phase::Ended {
                        check: Check::Pending,
                        ..
                    }
                ));
            })
        });
    }
}
