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
use hack_desktop_core::config_edit::lifecycle::{AddKind, Stage};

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
    "up": { "before": ["aws sso login", { "name": "migrate", "command": "bun run db:migrate", "persistent": true }] },
    "processes": [{ "name": "queue-ui", "command": "bun run queue:ui" }]
  },
  "startup": [{ "run": "bun run dev", "persistent": true }],
  "sessions": { "mux": "tmux" },
  "tools": { "bun": { "version": "1.3" } }
}
"#;

/// A native file with every stage in use, for Overview and Lifecycle.
const FULL: &str = r#"{
  "schema_version": 1,
  "name": "storefront",
  "services": {
    "api": { "image": "ghcr.io/storefront/api:dev", "depends_on": [{ "service": "postgres", "condition": "healthy" }, { "service": "redis", "condition": "started" }] },
    "web": { "image": "ghcr.io/storefront/web:dev", "depends_on": [{ "service": "api", "condition": "started" }] },
    "worker": { "image": "ghcr.io/storefront/worker:dev", "depends_on": [{ "service": "postgres", "condition": "healthy" }] },
    "postgres": { "image": "postgres:17" },
    "redis": { "image": "redis:7" }
  },
  "routes": { "http": {
    "api": { "service": "api", "port": 3000, "hostname": "api" },
    "web": { "service": "web", "port": 5173, "hostname": "www" }
  } },
  "host": {
    "up": {
      "before": [
        { "name": "aws-login", "command": { "shell": "aws sso login" } },
        { "name": "migrate", "command": { "exec": ["bun", "run", "db:migrate"] }, "cwd": "packages/db" }
      ],
      "after": [{ "name": "seed", "command": { "exec": ["bun", "run", "db:seed"] }, "cwd": "packages/db" }]
    },
    "down": { "before": [{ "name": "flush", "command": { "exec": ["bun", "run", "queue:flush"] } }] },
    "processes": {
      "queue-ui": { "command": { "exec": ["bun", "run", "queue:ui"] } },
      "tunnel": { "command": { "exec": ["cloudflared", "tunnel", "run", "storefront"] } }
    }
  }
}
"#;

const FRAMES: [&str; 34] = [
    "config-overview",
    "config-lifecycle",
    "config-add-step",
    "config-add-helper",
    "config-lifecycle-legacy",
    "config-source",
    "config-form-syntax",
    "config-loading",
    "config-missing",
    "config-cant-read",
    "config-changed-outside",
    "config-dirty-invalid",
    "config-saved",
    "config-read-only",
    "config-viewed-compose",
    "config-not-committed",
    "config-not-committed-no-config",
    "config-settings",
    "config-add-option",
    "config-add-option-picked",
    "config-add-option-empty",
    "config-services",
    "config-services-legacy",
    "config-convert-panel",
    "config-convert-blocked",
    "config-convert-ready",
    "config-convert-done",
    "config-converted-read-only",
    "config-quit-prompt",
    "config-quit-stopped",
    "global-config",
    "global-config-invalid",
    "global-config-add-option",
    "global-config-missing",
];

/// Services as a native file writes them; api waits on a `cache` the file
/// doesn't define.
const SERVICES: &str = r#"{
  "schema_version": 1,
  "name": "storefront",
  "services": {
    "api": {
      "image": "ghcr.io/storefront/api:dev",
      "command": { "exec": ["api", "--port", "3000"] },
      "restart": { "kind": "on-failure" },
      "depends_on": [{ "service": "postgres", "condition": "ready" }, { "service": "redis", "condition": "started" }, { "service": "cache", "condition": "started" }],
      "environment": { "LOG_LEVEL": { "literal": "info" }, "DATABASE_URL": { "env_ref": "DATABASE_URL" }, "REDIS_URL": { "env_ref": "REDIS_URL" } }
    },
    "web": { "image": "ghcr.io/storefront/web:dev", "depends_on": [{ "service": "api", "condition": "started" }] },
    "worker": { "image": "ghcr.io/storefront/worker:dev", "depends_on": [{ "service": "postgres", "condition": "ready" }, { "service": "redis", "condition": "started" }] },
    "postgres": { "image": "postgres:17" },
    "redis": { "image": "redis:7" }
  },
  "routes": { "http": {
    "api": { "service": "api", "port": 3000, "hostname": "api" },
    "web": { "service": "web", "port": 5173, "hostname": "www" }
  } }
}
"#;

/// Settings as a project writes them; the dev host has an underscore.
const SETTINGS: &str = r#"{
  "schema_version": 1,
  "name": "storefront",
  "dev_host": "storefront_web.example.test",
  "open": { "prefer": "dev" },
  "internal": { "dns": true, "tls": true },
  "oauth": { "enabled": false },
  "sessions": { "mux": "none" },
  "worktree": { "auto_branch": true },
  "services": { "web": { "image": "ghcr.io/storefront/web:dev" } }
}
"#;

/// A Compose file a legacy project still has, opened from Files.
const COMPOSE: &str = "services:\n  api:\n    image: ghcr.io/storefront/api:dev\n    ports:\n      - \"3000\"\n  web:\n    image: ghcr.io/storefront/web:dev\n    depends_on:\n      - api\n";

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

fn setup(
    app: &mut HackApp,
    frame: &str,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<HackApp>,
) {
    app.tab = TAB;
    app.config.selection = Selection {
        root: ROOT.into(),
        branch: Some("feature-search".into()),
        ..Selection::default()
    };
    app.config.project = app.model.selected_key();
    if let Some(state) = frame.strip_prefix("global-config") {
        let name = if state == "-add-option" {
            "global-config"
        } else {
            frame
        };
        app.show_configuration_fixture(name, window, cx);
        if state == "-add-option" {
            app.toggle_add_option(window, cx);
        }
        return;
    }
    if frame == "config-converted-read-only" {
        // After Convert: the CLI pins hack.project.json, so it is shown
        // read-only with Undo as the way back (HACK-2905).
        let file = Path::new(ROOT).join(".hack/hack.project.json");
        let mut converted = Buffer::from_text(&file, Format::Json, NATIVE);
        converted.set_read_only(true);
        app.config.file = file.clone();
        app.config.buffers.insert(file, converted);
        app.config.load = Load::Ready;
        app.config.converted = true;
        app.config.refresh_issues();
        app.config.section = Section::Services;
        return;
    }
    if let Some(state) = frame.strip_prefix("config-convert-") {
        // Real CLI output, captured from scratch projects
        // (`core/tests/fixtures/convert`).
        use hack_desktop_core::config_edit::convert::{Preview, parse, parse_adoption};
        macro_rules! fixture {
            ($name:literal) => {
                include_str!(concat!("../../../core/tests/fixtures/convert/", $name))
            };
        }
        install(app, buffer(LEGACY));
        app.config.section = Section::Overview;
        app.config.convert = match state {
            "blocked" => super::convert::Flow::Preview(Preview {
                mapping: parse(fixture!("import-route-refused.json")),
                conversion: Some(parse_adoption(fixture!("adopt-dry-no-instance.json"))),
            }),
            "ready" => super::convert::Flow::Preview(Preview {
                mapping: parse(fixture!("import-volumes-refused.json")),
                conversion: Some(parse_adoption(fixture!("adopt-dry-stop-ready.json"))),
            }),
            "done" => super::convert::Flow::Done {
                at: SystemTime::now(),
            },
            _ => super::convert::Flow::Closed,
        };
        return;
    }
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
                    path: JsonPath::parse("/lifecycle/up/before/1/command"),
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
                    path: JsonPath::parse("/lifecycle/up/before/1/command"),
                    value: json!(""),
                })
                .expect("fixture edit");
            install(app, draft);
            app.config.section = Section::Lifecycle;
        }
        "config-quit-prompt" | "config-quit-stopped" => {
            let mut draft = buffer(LEGACY);
            let stopped = frame == "config-quit-stopped";
            draft
                .edit(Op::Set {
                    path: JsonPath::parse("/lifecycle/up/before/1/command"),
                    value: json!("bun run db:migrate:dev"),
                })
                .expect("fixture edit");
            install(app, draft);
            app.note_draft_owner(&config_path(Path::new(ROOT)));
            app.config.section = Section::Lifecycle;
            if stopped {
                // Save all's save didn't land (a raced write): the quit was
                // cancelled and Config shows the file, still dirty.
                app.config.error = Some(super::quit::STOPPED.into());
            } else {
                // A second draft: the global file, waiting in the other pane.
                let global = Path::new(super::global::FIXTURE_PATH);
                let mut other = Buffer::from_text(
                    global,
                    Format::Json,
                    "{\n  \"sessions\": { \"mux\": \"tmux\" }\n}\n",
                );
                other.set_text("{\n  \"sessions\": { \"mux\": \"none\" }\n}\n");
                app.parked_config
                    .buffers
                    .insert(global.to_path_buf(), other);
                app.draft_owners
                    .insert(global.to_path_buf(), super::DraftOwner::Global);
                let files = app.dirty_drafts().len();
                app.quit = hack_desktop_core::config_edit::quit::Flow::Asking {
                    intent: hack_desktop_core::config_edit::quit::Intent::Quit,
                    files,
                };
            }
        }
        "config-saved" => {
            install(app, buffer(NATIVE));
            app.config.saved_at = Some(SystemTime::now());
            app.config.cli = CliState::Checked {
                at: SystemTime::now(),
                result: CliCheck::Valid,
            };
            app.config.section = Section::Overview;
        }
        "config-read-only" => {
            let mut draft = buffer(LEGACY);
            draft.set_read_only(true);
            install(app, draft);
            app.config.section = Section::Settings;
        }
        "config-overview" => {
            install(app, buffer(FULL));
            app.config.section = Section::Overview;
        }
        "config-lifecycle" => {
            let mut draft = buffer(FULL);
            // The user is renaming migrate and typed a name the compiler refuses.
            draft
                .edit(Op::Set {
                    path: JsonPath::parse("/host/up/before/1/name"),
                    value: json!("Migrate DB"),
                })
                .expect("fixture edit");
            install(app, draft);
            app.config.section = Section::Lifecycle;
            app.config.expanded = Some(JsonPath::parse("/host/up/before/1"));
        }
        "config-add-step" | "config-add-helper" => {
            install(app, buffer(FULL));
            app.config.section = Section::Lifecycle;
            let helper = frame == "config-add-helper";
            let kind = if helper {
                AddKind::SharedHelper
            } else {
                AddKind::Stage(Stage::BeforeStart)
            };
            app.open_add_step(kind, window, cx);
            let (name, command) = if helper {
                ("dev-proxy", "bunx http-server -p 4010")
            } else {
                ("check-vpn", "scutil --nc status storefront-vpn")
            };
            if let Some(dialog) = app.config.add.as_ref() {
                for (state, value) in [(&dialog.name, name), (&dialog.command, command)] {
                    let value = value.to_owned();
                    state.update(cx, |state, cx| state.set_value(value, window, cx));
                }
            }
        }
        "config-lifecycle-legacy" => {
            install(app, buffer(LEGACY));
            app.config.section = Section::Lifecycle;
        }
        "config-viewed-compose" => {
            // Clicked in Files: Hack reads hack.config.json, so the Compose
            // file is only shown, read-only, with the way back.
            let path = Path::new(ROOT).join(".hack/docker-compose.yml");
            let mut viewed = Buffer::from_text(&path, Format::Text, COMPOSE);
            viewed.set_read_only(true);
            app.config.viewing = Some(path.clone());
            app.config.viewing_reads = Some(config_path(Path::new(ROOT)));
            app.config.file = path.clone();
            app.config.buffers.insert(path, viewed);
            app.config.load = Load::Ready;
            app.config.refresh_issues();
            app.config.mode = Mode::Source;
        }
        "config-not-committed" => {
            // The Config tab's tag opens this section; the list is the
            // shared Git status read the tag counts.
            install(app, buffer(NATIVE));
            app.show_changes_fixture("changes-dirty");
            app.tab = TAB;
            app.config.section = Section::NotCommitted;
        }
        "config-settings" => {
            install(app, buffer(SETTINGS));
            app.config.global_mux = super::settings::GlobalMux::Read(Some("tmux".into()));
            app.config.section = Section::Settings;
        }
        "config-add-option" | "config-add-option-empty" => {
            install(
                app,
                buffer(&SETTINGS.replace("storefront_web", "storefront-web")),
            );
            app.config.section = Section::Settings;
            app.toggle_add_option(window, cx);
            if frame == "config-add-option-empty" {
                let search = app
                    .config
                    .add_option
                    .as_ref()
                    .map(super::settings::AddOption::search);
                if let Some(search) = search {
                    search.update(cx, |state, cx| state.set_value("retry", window, cx));
                }
            }
        }
        "config-add-option-picked" => {
            install(
                app,
                buffer(&SETTINGS.replace("storefront_web", "storefront-web")),
            );
            app.config.section = Section::Settings;
            if let Some(field) =
                hack_desktop_core::config_edit::settings::field("native.startTimeoutSeconds")
            {
                app.pick_option(field, cx);
            }
        }
        "config-services" => {
            install(app, buffer(SERVICES));
            app.config.section = Section::Services;
            app.config.expanded_service = Some("api".into());
        }
        "config-services-legacy" => {
            install(app, buffer(LEGACY));
            app.config.section = Section::Services;
        }
        "config-not-committed-no-config" => {
            // No config yet, but Hack files changed: the list still shows.
            app.config.load = Load::Missing;
            app.show_changes_fixture("changes-dirty");
            app.tab = TAB;
            app.config.section = Section::NotCommitted;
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
                            setup(&mut app, frame, window, cx);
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
