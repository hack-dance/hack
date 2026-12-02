//! Render each Config state with the app's real component and synthetic
//! config text. Nothing is read from a user's checkout: every buffer is built
//! from the text below, and the fixture paths don't exist.

use std::{path::Path, sync::Arc, time::SystemTime};

use gpui_kit::{
    AppContext as _, Bounds, HeadlessAppContext, WindowBounds, WindowOptions,
    component::{Theme, ThemeMode},
    px, size,
    test::TestWindowExt as _,
};
use hack_desktop_core::{
    config_edit::{
        Buffer, Format, JsonPath, Op, Section,
        disk::{self, DiskState},
        validate::CliCheck,
    },
    fixtures::{self, Fixture},
};
use serde_json::json;

use super::{CliState, Load, Mode, Selection, TAB, config_path};
use crate::view::HackApp;

const ROOT: &str = "/work/storefront";

/// A native file, written the way people write it.
const NATIVE: &str = r#"{
  "schema_version": 1,
  "name": "storefront",
  "services": {
    "api": { "image": "ghcr.io/storefront/api:dev", "command": { "exec": ["api", "--port", "3000"] } },
    "web": { "image": "ghcr.io/storefront/web:dev" }
  },
  "routes": { "http": { "api": { "service": "api", "port": 3000, "hostname": "api" } } },
  "host": {
    "up": { "before": [
      { "name": "aws-login", "command": { "shell": "aws sso login" } },
      { "name": "migrate", "command": { "exec": ["bun", "run", "db:migrate"] }, "cwd": "packages/db" }
    ] }
  }
}
"#;

/// A legacy settings file: services and routes live in docker-compose.yml.
const LEGACY: &str = r#"{
  "name": "storefront",
  "dev_host": "storefront.example.test",
  "internal": { "dns": true, "tls": true },
  "lifecycle": {
    "up": { "before": [{ "name": "migrate", "run": "bun run db:migrate" }] }
  },
  "sessions": { "mux": "tmux" },
  "tools": { "bun": { "version": "1.3" } }
}
"#;

const FRAMES: [&str; 9] = [
    "config-source",
    "config-form-syntax",
    "config-loading",
    "config-missing",
    "config-cant-read",
    "config-changed-outside",
    "config-dirty-invalid",
    "config-saved",
    "config-read-only",
];

fn buffer(text: &str) -> Buffer {
    Buffer::from_text(&config_path(Path::new(ROOT)), Format::Json, text)
}

fn install(app: &mut HackApp, buffer: Buffer) {
    let file = config_path(Path::new(ROOT));
    app.config.file = file.clone();
    app.config.buffers.insert(file, buffer);
    app.config.load = Load::Ready;
    app.config.refresh_issues();
}

fn setup(app: &mut HackApp, frame: &str) {
    app.tab = TAB;
    app.config.selection = Selection {
        root: ROOT.into(),
        branch: Some("feature-search".into()),
        ..Selection::default()
    };
    app.config.project = app.model.selected_key();
    match frame {
        "config-source" | "config-form-syntax" => {
            let mut draft = buffer(NATIVE);
            // The user dropped a comma at the end of line 11 in Source.
            draft.set_text(&NATIVE.replace("aws sso login\" } },", "aws sso login\" } }"));
            install(app, draft);
            app.config.section = Section::Lifecycle;
            app.config.mode = if frame == "config-source" {
                Mode::Source
            } else {
                Mode::Form
            };
        }
        "config-loading" => app.config.load = Load::Loading,
        "config-missing" => app.config.load = Load::Missing,
        "config-cant-read" => {
            install(
                app,
                buffer(&LEGACY.replace("\"tls\": true }", "\"tls\": true },,")),
            );
            app.config.section = Section::Settings;
        }
        "config-changed-outside" => {
            let mut draft = buffer(LEGACY);
            draft
                .edit(Op::Set {
                    path: JsonPath::parse("/lifecycle/up/before/0/run"),
                    value: json!("bun run db:migrate --seed"),
                })
                .expect("fixture edit");
            let theirs = LEGACY.replace("\"tmux\"", "\"none\"");
            let permissions = std::fs::metadata("/")
                .expect("fixture permissions")
                .permissions();
            draft.observe(DiskState::Present {
                hash: disk::hash(theirs.as_bytes()),
                bytes: theirs.into_bytes(),
                permissions,
            });
            install(app, draft);
            app.config.section = Section::Lifecycle;
        }
        "config-dirty-invalid" => {
            let mut draft = buffer(LEGACY);
            draft
                .edit(Op::Set {
                    path: JsonPath::parse("/lifecycle/up/before/0/run"),
                    value: json!(""),
                })
                .expect("fixture edit");
            install(app, draft);
            app.config.section = Section::Lifecycle;
        }
        "config-saved" => {
            install(app, buffer(NATIVE));
            app.config.saved_at = Some(SystemTime::now());
            app.config.cli = CliState::Checked {
                at: SystemTime::now(),
                result: CliCheck::Valid,
                after_save: true,
            };
            app.config.section = Section::Overview;
        }
        "config-read-only" => {
            let mut draft = buffer(LEGACY);
            draft.set_read_only(true);
            install(app, draft);
            app.config.section = Section::Settings;
        }
        _ => unreachable!(),
    }
}

/// Uses the same headless renderer as the other desktop fixtures.
pub(crate) fn run(dir: &Path) {
    std::fs::create_dir_all(dir).expect("config screenshot directory");
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(hack_desktop_ui::icons::Assets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(hack_desktop_ui::tokens::init);
    for (mode, suffix) in [(ThemeMode::Light, "light"), (ThemeMode::Dark, "dark")] {
        cx.update(|cx| Theme::change(mode, None, cx));
        for frame in FRAMES {
            let opts = WindowOptions {
                focus: false,
                show: false,
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: Default::default(),
                    size: size(px(1280.), px(800.)),
                })),
                ..crate::window_options()
            };
            let (handle, _app) = cx
                .update(|cx| {
                    gpui_kit::open_window(opts, cx, |window, cx| {
                        cx.new(|cx| {
                            let fixture = Fixture::Running;
                            let mut app =
                                HackApp::new(crate::source_for(Some(fixture)), false, window, cx);
                            app.select(fixtures::selected(fixture));
                            setup(&mut app, frame);
                            app
                        })
                    })
                })
                .expect("config screenshot window");
            // Two frames: the first creates the Source editor, the second
            // draws it with its diagnostics.
            for _ in 0..2 {
                cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                    .expect("render config");
            }
            let path = dir.join(format!("{frame}-{suffix}.png"));
            cx.capture_screenshot(handle)
                .expect("capture config")
                .save(&path)
                .expect("save config");
            println!("{}", path.display());
            cx.update_window(handle, |_, window, _| window.remove_window())
                .ok();
        }
    }
}
