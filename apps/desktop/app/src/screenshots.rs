//! Offscreen rendering of every fixture state, light and dark, to PNG.
//!
//! Uses GPUI's headless renderer (WGPU on Linux, Metal on macOS). No window
//! is shown and no display server is needed beyond a Vulkan device (a
//! software one such as lavapipe works).

use std::path::Path;
use std::sync::Arc;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, HeadlessAppContext, WindowOptions};
use hack_desktop_core::fixtures::{self, Fixture};
use hack_desktop_core::logs::fixtures::LogsFixture;

use crate::view::HackApp;

fn fixture_context() -> HeadlessAppContext {
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(hack_desktop_ui::icons::Assets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        crate::theme::init(cx);
        #[cfg(target_os = "linux")]
        crate::theme::capture_fonts(cx);
    });
    cx
}

#[cfg(hack_terminal)]
pub(crate) fn run_command_drawer(dir: &Path) {
    crate::command_control::capture(dir, &mut fixture_context());
}

/// Proof that every loader turns: the Upgrade pane while it checks and the
/// project list while it loads, each captured twice a quarter turn apart in
/// light and dark (`spin-<view>-<mode>-a|b.png`), then with
/// `App::reduce_motion` (`-still-a|b`). Panics if a moving pair is identical
/// or a still pair differs.
pub fn run_spinner_frames(dir: &Path) {
    std::fs::create_dir_all(dir).expect("create spinner frame dir");
    let mut cx = fixture_context();
    let views: [(&str, Fixture); 2] =
        [("upgrade", Fixture::Upgrade), ("loading", Fixture::Loading)];
    for (view, f) in views {
        for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
            for still in [false, true] {
                cx.update(|cx| {
                    Theme::change(mode, None, cx);
                    cx.set_reduce_motion(still);
                });
                let opts = WindowOptions {
                    focus: false,
                    show: false,
                    ..crate::health_fixtures::window_options(Some(f))
                };
                let (handle, _app) = cx
                    .update(|cx| {
                        gpui_kit::open_window(opts, cx, |window, cx| {
                            cx.new(|cx| {
                                let mut app =
                                    HackApp::new(crate::source_for(Some(f)), false, window, cx);
                                app.select(fixtures::selected(f));
                                if f == Fixture::Upgrade {
                                    // "Checking for the upgrade…": no result yet.
                                    app.show_upgrade_now();
                                    app.upgrade.check = None;
                                }
                                app
                            })
                        })
                    })
                    .expect("open offscreen window");
                let mut frames = Vec::new();
                for frame in ["a", "b"] {
                    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                        .expect("render");
                    let img = cx.capture_screenshot(handle).expect("offscreen rendering");
                    let still_tag = if still { "-still" } else { "" };
                    let path = dir.join(format!("spin-{view}-{suffix}{still_tag}-{frame}.png"));
                    img.save(&path).expect("write png");
                    println!("{}", path.display());
                    frames.push(img);
                    // A quarter of a turn on the headless clock (the
                    // window's executor runs on wall time in the app).
                    cx.advance_clock(hack_desktop_ui::components::SPIN / 4);
                }
                let moved = frames[0].as_raw() != frames[1].as_raw();
                assert_eq!(
                    moved, !still,
                    "{view} {suffix}: the loader must turn unless reduce motion is set"
                );
                cx.update(|cx| cx.set_reduce_motion(false));
            }
        }
    }
}

pub fn run(dir: &Path, fixture: Option<Fixture>) {
    std::fs::create_dir_all(dir).expect("create screenshot dir");
    let mut cx = fixture_context();
    // Every app fixture, then every Logs tab fixture on its base project state.
    let mut shots: Vec<(&'static str, Fixture, Option<LogsFixture>)> =
        Fixture::ALL.iter().map(|f| (f.name(), *f, None)).collect();
    for l in LogsFixture::ALL {
        let base = if l == LogsFixture::Stopped {
            Fixture::Stopped
        } else {
            Fixture::Running
        };
        shots.push((l.name(), base, Some(l)));
    }
    shots.push(("service-stats", Fixture::Usage, None));
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        for &(name, f, logs) in shots
            .iter()
            .filter(|(_, f, logs)| fixture.is_none_or(|selected| selected == *f && logs.is_none()))
        {
            cx.update(|cx| Theme::change(mode, None, cx));
            let opts = WindowOptions {
                focus: false,
                show: false,
                ..crate::health_fixtures::window_options(Some(f))
            };
            let (handle, _app) = cx
                .update(|cx| {
                    gpui_kit::open_window(opts, cx, |window, cx| {
                        cx.new(|cx| {
                            let mut app =
                                HackApp::new(crate::source_for(Some(f)), false, window, cx);
                            app.select(fixtures::selected(f));
                            crate::health_fixtures::open(&mut app, f, window, cx);
                            // No controls are clicked during capture. Show the
                            // enabled appearance of checked fixture commands.
                            if matches!(f, Fixture::DoctorHealth | Fixture::ErrorsSheet) {
                                app.live = true;
                            }
                            if fixtures::loads_doctor(f) {
                                app.show_doctor_now();
                                if !fixtures::opens_doctor(f) {
                                    app.show_project();
                                }
                            }
                            if fixtures::opens_hackd(f) {
                                app.show_hackd_now();
                            }
                            if fixtures::opens_upgrade(f) {
                                app.show_upgrade_now();
                            }
                            if fixtures::loads_usage(f) {
                                app.show_usage_now();
                            }
                            if f.name().starts_with("config-") {
                                app.show_configuration_fixture(f.name(), window, cx);
                            }
                            if f.name().starts_with("resources-") {
                                if f.name() == "resources-unavailable" {
                                    app.simulate_daemon_unavailable(false);
                                }
                                app.show_resources_fixture(f.name(), cx);
                                if matches!(
                                    f.name(),
                                    "resources-inventory"
                                        | "resources-confirm"
                                        | "resources-partial"
                                ) {
                                    app.show_resource_inventory_fixture(f.name());
                                }
                            }
                            if f.name().starts_with("catalog-") {
                                app.show_catalog_fixture(f.name(), window, cx);
                            }
                            if f.name().starts_with("changes-") {
                                app.show_changes_fixture(f.name());
                            }
                            if name == "service-stats" {
                                app.show_stats_fixture(window, cx);
                            }
                            if f.name().starts_with("copies-") {
                                app.show_copies_fixture(f.name());
                            }
                            if f.name().starts_with("env-") {
                                app.show_env_fixture(f.name(), window, cx);
                            }
                            if f == Fixture::Files {
                                app.show_files_fixture(window, cx);
                            }
                            if matches!(
                                f,
                                Fixture::DaemonDown | Fixture::DaemonMismatch | Fixture::HackdOff
                            ) {
                                app.simulate_daemon_unavailable(f == Fixture::DaemonMismatch);
                            }
                            if let Some(a) = fixtures::local(f).in_flight {
                                app.simulate_in_flight(a);
                            }
                            if matches!(f, Fixture::StartupReady | Fixture::StartupPartial) {
                                app.show_startup_fixture(f == Fixture::StartupReady);
                            }
                            if let Some(error) = fixtures::action_refusal(f) {
                                app.simulate_refusal(error);
                            }
                            if let Some(l) = logs {
                                app.show_logs_fixture(l, window, cx);
                            }
                            app
                        })
                    })
                })
                .expect("open offscreen window");
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .expect("render");
            // The terminal panel's tabs start on the first frame; let their
            // output arrive, then draw again.
            #[cfg(hack_terminal)]
            cx.update_window(handle, |_, window, cx| {
                if f == Fixture::Files {
                    _app.update(cx, HackApp::toggle_panel);
                    window.render_frame(cx);
                }
                _app.update(cx, |app, cx| {
                    app.settle_terminals(cx);
                    if f == Fixture::DoctorFixAll {
                        app.settle_command_fixture(cx);
                    }
                });
                window.render_frame(cx);
                window.render_frame(cx);
            })
            .expect("settle");
            if f == Fixture::GroupedSidebar {
                cx.update_window(handle, |_, window, cx| {
                    window.click("copy-storefront-1", cx);
                    // Copies stay open until collapsed (HACK-2848): close the
                    // main copy opened at launch, so feature-search is the
                    // only open copy.
                    window.render_frame(cx);
                    window.click("copy-caret-storefront-0", cx);
                    assert_eq!(
                        _app.read(cx)
                            .model
                            .selected_key()
                            .and_then(|key| key.branch),
                        Some("feature-search".into()),
                    );
                    _app.update(cx, |app, _cx| {
                        app.show_usage_now();
                        #[cfg(hack_terminal)]
                        app.toggle_panel(_cx);
                    });
                    window.render_frame(cx);
                    // Other instances moved to the Instances tab; the header's
                    // switcher names the selected one.
                    assert!(window.find("instance-switcher").visible());
                    window.hover("service-web", cx);
                })
                .expect("select worktree and hover a service");
            }
            let img = cx
                .capture_screenshot(handle)
                .expect("offscreen rendering must be available");
            let suffix = if mode == ThemeMode::Dark {
                "dark"
            } else {
                "light"
            };
            let path = dir.join(format!("{name}-{suffix}.png"));
            img.save(&path).expect("write png");
            println!("{}", path.display());
            if f == Fixture::Files {
                // The same panel with a service as its root (read-only).
                cx.update_window(handle, |_, window, cx| {
                    _app.update(cx, |app, _| app.show_files_panel_service("api"));
                    window.render_frame(cx);
                    window.render_frame(cx);
                })
                .expect("service root");
                let path = dir.join(format!("files-service-{suffix}.png"));
                cx.capture_screenshot(handle)
                    .expect("capture service root")
                    .save(&path)
                    .expect("write png");
                println!("{}", path.display());
            }
            if f == Fixture::GroupedSidebar {
                // Archived: two projects whose folders are gone and a removed
                // worktree, collapsed above; expanded here.
                cx.update_window(handle, |_, window, cx| {
                    window.click("archived-toggle", cx);
                    assert!(_app.read(cx).archived_open);
                    window.render_frame(cx);
                })
                .expect("expand archived");
                let path = dir.join(format!("archived-sidebar-{suffix}.png"));
                cx.capture_screenshot(handle)
                    .expect("capture archived")
                    .save(&path)
                    .expect("write archived png");
                println!("{}", path.display());
                cx.update_window(handle, |_, window, cx| {
                    window.click("archived-toggle", cx);
                    window.render_frame(cx);
                })
                .expect("collapse archived");
                // HACK-2848: carets toggle rows; the selection stays put.
                let selected = cx.update(|cx| _app.read(cx).model.selected_key());
                for (frame, clicks) in [
                    ("sidebar-collapsed", &["project-caret-storefront"][..]),
                    (
                        "sidebar-two-open",
                        &["project-caret-storefront", "project-caret-docs-site"][..],
                    ),
                ] {
                    cx.update_window(handle, |_, window, cx| {
                        for id in clicks {
                            window.click(*id, cx);
                        }
                        window.render_frame(cx);
                    })
                    .expect("toggle sidebar rows");
                    assert_eq!(
                        cx.update(|cx| _app.read(cx).model.selected_key()),
                        selected,
                        "a caret never changes the selection"
                    );
                    let path = dir.join(format!("{frame}-{suffix}.png"));
                    cx.capture_screenshot(handle)
                        .expect("capture sidebar")
                        .save(&path)
                        .expect("write sidebar png");
                    println!("{}", path.display());
                }
                cx.update_window(handle, |_, window, cx| {
                    window.click("project-caret-docs-site", cx);
                    window.render_frame(cx);
                })
                .expect("restore sidebar rows");
                cx.update_window(handle, |_, window, cx| {
                    window.hover("service-api", cx);
                    window.within("service-api").click("select-service", cx);
                    let selected = _app
                        .read(cx)
                        .model
                        .selected_service()
                        .expect("service selected");
                    assert_eq!(selected.name, "api");
                    assert_eq!(
                        selected.destination,
                        hack_desktop_core::viewmodel::ServiceDestination::Logs
                    );
                    assert_eq!(_app.read(cx).selected_service(), Some("api"));
                    {
                        use hack_desktop_core::state::Action;
                        let app = _app.read(cx);
                        let detail = app.model.detail().expect("selected copy detail");
                        let mut row = detail
                            .services
                            .iter()
                            .find(|row| row.name == "api")
                            .expect("running service")
                            .clone();
                        assert!(app.can_run_service_action(&detail, &row, Action::Stop));
                        row.running = false;
                        assert!(app.can_run_service_action(&detail, &row, Action::Restart));
                        assert!(!app.can_run_service_action(&detail, &row, Action::Stop));
                        row.compose_container = false;
                        assert!(!app.can_run_service_action(&detail, &row, Action::Restart));
                    }
                    _app.update(cx, |app, cx| {
                        app.set_service_tab(crate::service_view::ServiceTab::Info, window, cx);
                    });
                    window.within("service-api").click("service-more", cx);
                    assert_eq!(
                        _app.read(cx)
                            .sidebar_menu
                            .as_ref()
                            .map(|(_, name)| name.as_str()),
                        Some("api")
                    );
                    assert!(window.try_find(("service-command", 6_usize)).is_some());
                })
                .expect("open the service row menu");
                let path = dir.join(format!("service-row-menu-{suffix}.png"));
                cx.capture_screenshot(handle)
                    .expect("capture service row menu")
                    .save(&path)
                    .expect("write service menu png");
                println!("{}", path.display());
                cx.update_window(handle, |_, window, cx| {
                    window.click(("service-command", 5_usize), cx);
                    let selection = _app
                        .read(cx)
                        .model
                        .selected_service()
                        .expect("service selected");
                    assert_eq!(selection.name, "api");
                    assert_eq!(
                        selection.destination,
                        hack_desktop_core::viewmodel::ServiceDestination::Files
                    );
                    assert_eq!(
                        _app.read(cx).service_pane.tab,
                        crate::service_view::ServiceTab::Files
                    );
                    window.hover("service-web", cx);
                    window.within("service-web").click("service-more", cx);
                    window.click(("service-command", 5_usize), cx);
                    let app = _app.read(cx);
                    let detail = app.model.detail().expect("copy detail");
                    assert_eq!(app.files_service(&detail).map(String::as_str), Some("web"));
                    window.click("copy-storefront-3", cx);
                    assert!(_app.read(cx).model.selected_service().is_none());
                    // Selecting release-2 opens it; feature-search stays open
                    // until its caret closes it (HACK-2848).
                    assert!(window.try_find("service-api").is_some());
                    assert!(window.try_find("service-deploy").is_some());
                    assert_eq!(
                        _app.read(cx).model.detail().and_then(|d| d.url),
                        Some("https://release-2.storefront.hack".into())
                    );
                    window.click("copy-storefront-1", cx);
                    window.hover("service-api", cx);
                    window.within("service-api").click("service-more", cx);
                    window.click(("service-command", 3_usize), cx);
                    assert_eq!(_app.read(cx).logs.model.service.as_deref(), Some("api"));
                    // Edit service (c17): Config › Services and routes with
                    // the row expanded and its Image focused.
                    window.hover("service-api", cx);
                    window.within("service-api").click("service-more", cx);
                    window.click(("service-command", 0_usize), cx);
                    assert_eq!(_app.read(cx).tab, crate::config_view::TAB);
                    assert!(_app.read(cx).config.edits_service("api"));
                    _app.update(cx, |app, cx| {
                        let mut snapshot = app.model.snapshot().expect("fixture snapshot").clone();
                        let project = snapshot
                            .projects
                            .projects
                            .iter_mut()
                            .find(|project| project.name == "storefront")
                            .expect("fixture project");
                        let instance = project
                            .branch_runtime
                            .iter_mut()
                            .find(|runtime| runtime.branch == "feature-search")
                            .expect("fixture branch");
                        instance
                            .runtime
                            .services
                            .retain(|service| service.service != "api");
                        let refresh = app.model.begin_refresh();
                        assert!(app.apply_refresh(refresh, Ok(snapshot), cx));
                        assert!(app.model.selected_service().is_none());
                        assert!(app.logs.model.service.is_none());
                    });
                    window.hover("service-web", cx);
                    window.within("service-web").click("service-more", cx);
                    window.click(("service-command", 5_usize), cx);
                    _app.update(cx, |app, cx| {
                        let mut snapshot = app.model.snapshot().expect("fixture snapshot").clone();
                        let project = snapshot
                            .projects
                            .projects
                            .iter_mut()
                            .find(|project| project.name == "storefront")
                            .expect("fixture project");
                        project.defined_services = vec!["api".into(), "web".into()];
                        project
                            .branch_runtime
                            .retain(|row| row.branch != "feature-search");
                        let refresh = app.model.begin_refresh();
                        assert!(app.apply_refresh(refresh, Ok(snapshot), cx));
                        let detail = app.model.detail().expect("primary copy detail");
                        assert!(detail.key.is_main());
                        assert!(detail.services.iter().any(|service| service.name == "web"));
                        assert_eq!(app.files_service(&detail).map(String::as_str), Some("api"));
                    });
                })
                .expect("activate Files and switch to a stopped copy");
            }
            cx.update_window(handle, |_, window, _cx| {
                #[cfg(hack_terminal)]
                if f == Fixture::DoctorFixAll {
                    _app.update(_cx, |app, cx| app.reset_command_drawer(window, cx));
                }
                window.remove_window();
            })
            .ok();
        }
    }
    if fixture.is_none() {
        setup_shots(dir, &mut cx);
    }
}

pub fn run_setup(dir: &Path) {
    std::fs::create_dir_all(dir).expect("create screenshot dir");
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(hack_desktop_ui::icons::Assets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(gpui_kit::init);
    setup_shots(dir, &mut cx);
}

/// Capture the setup screens with fixture reports, using the normal window renderer.
fn setup_shots(dir: &Path, cx: &mut HeadlessAppContext) {
    for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
        for name in crate::setup_frames::NAMES {
            cx.update(|cx| Theme::change(mode, None, cx));
            let mut opts = WindowOptions {
                focus: false,
                show: false,
                ..crate::window_options()
            };
            if let Some(gpui_kit::WindowBounds::Windowed(bounds)) = &mut opts.window_bounds {
                bounds.size = gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(800.));
            }
            let base = if name.starts_with("h24") {
                Fixture::CliMissing
            } else {
                Fixture::Empty
            };
            let (handle, _app) = cx
                .update(|cx| {
                    gpui_kit::open_window(opts, cx, |window, cx| {
                        cx.new(|cx| {
                            let mut app =
                                HackApp::new(crate::source_for(Some(base)), false, window, cx);
                            crate::setup_frames::load(&mut app, name);
                            app
                        })
                    })
                })
                .expect("open offscreen window");
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .expect("render");
            let img = cx.capture_screenshot(handle).expect("capture setup window");
            let path = dir.join(format!("{name}-{suffix}.png"));
            img.save(&path).expect("write png");
            println!("{}", path.display());
            cx.update_window(handle, |_, window, _| window.remove_window())
                .ok();
        }
    }
}

/// One step of the click-through: a name and what the click does.
type Step = (
    &'static str,
    fn(&mut HackApp, &mut gpui_kit::Window, &mut gpui_kit::Context<HackApp>),
);

/// Render the window after each step of a short click-through on the
/// `running` fixture, dark: search, select, start, tabs, Doctor. Each step
/// calls the method its click handler calls; it is not a synthetic mouse
/// event. Frames are written as `NN-step.png`.
pub fn sequence(dir: &Path) {
    std::fs::create_dir_all(dir).expect("create sequence dir");
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(hack_desktop_ui::icons::Assets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(crate::theme::init);
    cx.update(crate::view::bind_keys);
    cx.update(|cx| Theme::change(ThemeMode::Dark, None, cx));
    let f = Fixture::Running;
    let opts = WindowOptions {
        focus: false,
        show: false,
        ..crate::window_options()
    };
    let (handle, view) = cx
        .update(|cx| {
            gpui_kit::open_window(opts, cx, |window, cx| {
                cx.new(|cx| {
                    let mut app = HackApp::new(crate::source_for(Some(f)), false, window, cx);
                    app.select(fixtures::selected(f));
                    app
                })
            })
        })
        .expect("open offscreen window");
    let steps: Vec<Step> = vec![
        ("open", |_, _, _| {}),
        ("search-bill", |app, window, cx| {
            app.type_search("bill", window, cx)
        }),
        ("select-billing-api", |app, window, cx| {
            app.type_search("", window, cx);
            app.select_project("billing-api".into(), cx);
        }),
        ("click-start", |app, _, cx| {
            app.run_action(hack_desktop_core::state::Action::Start, cx);
        }),
        ("select-storefront", |app, _, cx| {
            app.select_project("storefront".into(), cx);
        }),
        ("select-branch-feature-search", |app, _, cx| {
            app.select_instance(
                hack_desktop_core::viewmodel::InstanceKey::branch("storefront", "feature-search"),
                cx,
            );
        }),
        ("select-branch-fix-login", |app, _, cx| {
            app.select_instance(
                hack_desktop_core::viewmodel::InstanceKey::branch("storefront", "fix-login"),
                cx,
            );
        }),
        ("search-branch-name", |app, window, cx| {
            app.type_search("fix", window, cx)
        }),
        ("select-storefront-again", |app, window, cx| {
            app.type_search("", window, cx);
            app.select_project("storefront".into(), cx);
        }),
        ("tab-env", |app, _, cx| app.set_tab(2, cx)),
        ("logs", |app, window, cx| {
            // The drawer is the log view where there is one.
            #[cfg(hack_terminal)]
            app.show_instance_terminal_logs(window, cx);
            #[cfg(not(hack_terminal))]
            {
                let _ = window;
                app.set_tab(1, cx);
            }
        }),
        ("tab-services", |app, _, cx| app.set_tab(0, cx)),
        ("open-doctor", |app, _, cx| app.open_doctor(None, cx)),
    ];
    #[cfg(hack_terminal)]
    let steps = {
        let mut steps = steps;
        steps.extend::<[Step; 5]>([
            ("panel-back-to-storefront", |app, _, cx| {
                app.select_project("storefront".into(), cx);
            }),
            ("panel-new-tab-menu", |app, _, cx| {
                app.open_menu(crate::terminal::Menu::Main, cx);
            }),
            ("panel-maximized", |app, _, cx| {
                app.open_menu(crate::terminal::Menu::Main, cx);
                app.toggle_maximize(cx);
            }),
            ("panel-collapsed", |app, _, cx| {
                app.toggle_maximize(cx);
                app.toggle_panel(cx);
            }),
            ("panel-open-again", |app, _, cx| app.toggle_panel(cx)),
        ]);
        steps
    };
    for (i, (name, step)) in steps.into_iter().enumerate() {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |app, cx| step(app, window, cx));
            window.render_frame(cx);
            #[cfg(hack_terminal)]
            {
                view.update(cx, |app, cx| app.settle_terminals(cx));
                window.render_frame(cx);
            }
        })
        .expect("step");
        let img = cx
            .capture_screenshot(handle)
            .expect("offscreen rendering must be available");
        let path = dir.join(format!("{i:02}-{name}.png"));
        img.save(&path).expect("write png");
        println!("{}", path.display());
    }
}

/// Render the four service detail states through the app's own fixture harness.
pub fn service_pane(dir: &Path) {
    use crate::service_view::{SERVICE_TAB_KEYS, ServiceMenu, ServiceTab};
    use gpui_kit::{Bounds, WindowBounds, px, size};
    use hack_desktop_core::viewmodel::InstanceKey;

    std::fs::create_dir_all(dir).expect("create service screenshot directory");
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(hack_desktop_ui::icons::Assets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(gpui_kit::init);
    cx.update(crate::view::bind_keys);
    for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
        cx.update(|cx| Theme::change(mode, None, cx));
        let (handle, app) = cx
            .update(|cx| {
                gpui_kit::open_window(
                    WindowOptions {
                        focus: false,
                        show: false,
                        window_bounds: Some(WindowBounds::Windowed(Bounds {
                            origin: Default::default(),
                            size: size(px(1280.), px(800.)),
                        })),
                        ..crate::window_options()
                    },
                    cx,
                    |window, cx| {
                        cx.new(|cx| {
                            HackApp::new(
                                crate::source_for(Some(Fixture::Branches)),
                                false,
                                window,
                                cx,
                            )
                        })
                    },
                )
            })
            .expect("open service fixture");
        for (shot, tab, menu, key) in [
            ("before", None, None, None),
            ("m02-service-logs", Some(ServiceTab::Logs), None, None),
            (
                "m07-logs-menu",
                Some(ServiceTab::Logs),
                Some(ServiceMenu::LogOptions),
                Some(3),
            ),
            (
                "m06-service-info",
                Some(ServiceTab::Info),
                Some(ServiceMenu::Actions),
                Some(1),
            ),
            (
                "m04-service-terminal",
                Some(ServiceTab::Terminal),
                None,
                Some(4),
            ),
            ("service-stats", Some(ServiceTab::Stats), None, Some(2)),
            ("service-files", Some(ServiceTab::Files), None, Some(5)),
        ] {
            cx.update_window(handle, |_, window, cx| {
                if let Some(key) = key {
                    let keystroke = gpui_kit::Keystroke::parse(SERVICE_TAB_KEYS[key - 1])
                        .expect("service shortcut");
                    window.dispatch_keystroke(keystroke, cx);
                }
                app.update(cx, |app, cx| {
                    let key = InstanceKey::branch("storefront", "feature-search");
                    match tab {
                        None => app.select_instance(key, cx),
                        Some(ServiceTab::Logs) if menu.is_none() => {
                            let key = app.model.selected_key().expect("selected copy");
                            app.select_service(key, "api".into(), window, cx);
                            app.logs.show_service_fixture();
                        }
                        #[cfg(hack_terminal)]
                        Some(ServiceTab::Terminal) => {
                            assert_eq!(app.service_pane.tab, ServiceTab::Terminal);
                            app.show_service_terminal_fixture(window, cx);
                        }
                        _ => {}
                    }
                    if let Some(tab) = tab {
                        assert_eq!(app.service_pane.tab, tab, "{shot}: service shortcut");
                    }
                });
                window.render_frame(cx);
                #[cfg(hack_terminal)]
                if tab == Some(ServiceTab::Terminal) {
                    app.update(cx, |app, cx| app.settle_terminals(cx));
                    window.render_frame(cx);
                }
                window.render_frame(cx);
                match menu {
                    Some(ServiceMenu::LogOptions) => window.click("service-log-options", cx),
                    Some(ServiceMenu::Actions) => window.click("service-actions", cx),
                    _ => {}
                }
                assert_eq!(app.read(cx).service_pane.menu, menu);
            })
            .expect("render service fixture");
            let path = dir.join(format!("{shot}-{suffix}.png"));
            cx.capture_screenshot(handle)
                .expect("read service screenshot")
                .save(&path)
                .expect("write service png");
            println!("{}", path.display());
            cx.update_window(handle, |_, window, cx| {
                if shot == "m02-service-logs" {
                    assert_eq!(app.read(cx).logs.model.service.as_deref(), Some("api"));
                    window.click("service-log-pause", cx);
                    assert!(app.read(cx).logs.model.paused);
                    window.click("service-log-pause", cx);
                    assert!(!app.read(cx).logs.model.paused);
                }
                if shot == "m07-logs-menu" {
                    window.click("log-all-services", cx);
                    assert!(app.read(cx).logs.model.service.is_none());
                    assert!(app.read(cx).service_pane.menu.is_none());
                }
                if shot == "m06-service-info" {
                    assert!(window.try_find("service-health-dot").is_some());
                }
                #[cfg(hack_terminal)]
                if shot == "m04-service-terminal" {
                    assert_eq!(app.read(cx).drive_tab_count(cx), Some(3));
                    let plus = window.find("term-new").bounds().origin.x;
                    window.click("term-new", cx);
                    window.render_frame(cx);
                    let plus_menu = window.find("term-menu").bounds().origin.x;
                    assert_eq!(plus_menu, plus);
                    window.click("term-dock-menu", cx);
                    window.render_frame(cx);
                    let more_menu = window.find("term-menu").bounds().origin.x;
                    assert!(more_menu > plus_menu);
                    window.click("term-dock-close", cx);
                    let drawer_key = if cfg!(target_os = "macos") {
                        "cmd-j"
                    } else {
                        "ctrl-shift-j"
                    };
                    window.press(drawer_key, cx);
                    assert_eq!(app.read(cx).drive_tab_count(cx), Some(3));
                }
            })
            .expect("exercise service pane controls");
        }
        #[cfg(hack_terminal)]
        capture_service_shell_reopen(&mut cx, handle, &app, dir, suffix);
        cx.update_window(handle, |_, window, _| window.remove_window())
            .ok();
    }
}

#[cfg(hack_terminal)]
fn capture_service_shell_reopen(
    cx: &mut HeadlessAppContext,
    handle: gpui_kit::AnyWindowHandle,
    app: &gpui_kit::Entity<HackApp>,
    dir: &Path,
    suffix: &str,
) {
    use crate::service_view::ServiceTab;
    use crate::terminal::ServiceShellFixture;
    use hack_desktop_term::view::Status;

    let fixture = ServiceShellFixture::new();
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.close_all_terminals(window, cx);
            fixture.install(app, Fixture::Branches, cx);
        });
    })
    .expect("install shell screenshot fixture");
    for (shot, active) in [("service-shell-ended", 1), ("service-shell-reopened", 2)] {
        cx.update_window(handle, |_, window, cx| {
            window.click(("service-tab", 3_usize), cx);
            let app = app.read(cx);
            assert_eq!(app.service_pane.tab, ServiceTab::Terminal);
            let key = app.model.selected_key().expect("selected branch");
            let sessions = app.panels.by_key[&key].sessions.clone();
            let shell = sessions.read(cx).tab(active).expect("active shell").clone();
            if active == 1 {
                ServiceShellFixture::exit(&shell, cx);
            } else {
                ServiceShellFixture::wait_for(&shell, "/app #", false, cx);
            }
            window.render_frame(cx);
            let sessions = sessions.read(cx);
            assert_eq!(sessions.tab_count(), active + 1);
            assert_eq!(sessions.active_index(), Some(active));
            let ended = sessions.tab(1).expect("original shell").read(cx);
            assert!(matches!(ended.status(), Status::Ended(_)));
        })
        .expect("exercise service shell reopen");
        let path = dir.join(format!("{shot}-{suffix}.png"));
        cx.capture_screenshot(handle)
            .expect("read shell screenshot")
            .save(&path)
            .expect("write shell png");
        println!("{}", path.display());
    }
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| app.close_all_terminals(window, cx));
    })
    .expect("close shell screenshot PTYs");
}
