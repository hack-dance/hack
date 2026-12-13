//! The project Config tab: the selected instance's own Hack config file.
//!
//! The file on disk is the source of truth. The app reads it into a draft
//! (`hack_desktop_core::config_edit::Buffer`), Form and Source edit that one
//! draft, and Save writes it back atomically after checking the file hasn't
//! changed since it was read. The CLI only checks (`hack config validate`).
//! Env values are not part of Config; the Env tab owns them.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use gpui_kit::component::{
    button::Button,
    input::{Editor, EditorState, InputEvent, Position},
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::{
    AnyElement, ClipboardItem, Context, Entity, IntoElement, ParentElement as _, SharedString,
    Styled as _, Subscription, Task, Window, div, prelude::*, px, relative,
};
use hack_desktop_core::{
    config::ConfigTarget,
    config_edit::{
        Buffer, DiskCheck, Format, JsonPath, MergeBlock, Op, OpenError, Phase, SaveError, Saved,
        Section,
        clock::short_time,
        disk,
        json::{self, Node},
        sections, settings as settings_catalog,
        validate::{self, CliCheck, DocKind, Issue, Severity},
    },
    viewmodel::InstanceKey,
};
use hack_desktop_ui::{
    components::{StyledExt as _, Ui, action_button, icon, primary_button, skeleton},
    icons::Glyph,
    tokens::{space, text},
};

use crate::view::HackApp;

mod convert;
mod global;
mod lifecycle;
mod overview;
mod quit;
pub(crate) use quit::DraftOwner;
#[cfg(feature = "screenshots")]
pub(crate) mod screenshots;
mod services;
mod settings;

pub(crate) const TAB: usize = 7;
/// Rows the form builds per section; the rest are one row that opens Source.
const FORM_ROWS: usize = 200;
/// Key names an Overview row lists before "and N more".
const SUMMARY_KEYS: usize = 8;
/// Characters of a value a form row shows.
const SUMMARY_CHARS: usize = 120;
/// The Env tab, where env values live.
const ENV_TAB: usize = 2;
const CONFIG_DIR: &str = ".hack";
/// The older project folder, still found by CLI discovery.
const LEGACY_DIR: &str = ".dev";
const COMPOSE_FILE: &str = "docker-compose.yml";
const CONFIG_FILE: &str = "hack.config.json";
/// The older TOML project file. Shown in Source as plain text.
const TOML_FILE: &str = "hack.toml";
/// The native file's earlier name, still read by discovery.
const PROJECT_FILE: &str = "hack.project.json";
const SECTION_LIST_W: gpui_kit::Pixels = px(200.);
const BAR_H: gpui_kit::Pixels = px(48.);
const DOCK_H: gpui_kit::Pixels = px(52.);
const PAIRED_W: gpui_kit::Pixels = px(112.);
const DOCK_BUTTON_W: gpui_kit::Pixels = px(96.);
const SEGMENT_W: gpui_kit::Pixels = px(72.);
/// How long Source waits after a keystroke before the draft re-parses.
const SOURCE_DEBOUNCE: Duration = Duration::from_millis(150);
/// How long the form waits after an edit before asking the CLI.
const CHECK_DEBOUNCE: Duration = Duration::from_millis(600);
/// How often the open file is compared with the disk while Config is open.
const WATCH_EVERY: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    Form,
    Source,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Selection {
    cli: Option<PathBuf>,
    root: PathBuf,
    branch: Option<String>,
    /// The project runs on the native backend; Restart must keep it.
    native: bool,
}

#[derive(Clone, Default, PartialEq, Eq)]
enum Load {
    #[default]
    Loading,
    /// No Hack config in this checkout.
    Missing,
    /// The file exists but isn't text the app can show.
    Unreadable(String),
    /// The checkout has two native config files; nothing is opened.
    Conflict(String),
    Ready,
}

#[derive(Clone, Default)]
enum CliState {
    #[default]
    Idle,
    Checking,
    Checked {
        at: SystemTime,
        result: CliCheck,
    },
}

struct SourceEditor {
    file: PathBuf,
    state: Entity<EditorState>,
    /// The text last pushed into or read from the editor.
    text: String,
    _subscription: Subscription,
}

/// The Config tab's state. Drafts are kept per file for as long as the window
/// lives, so switching tabs, instances or projects never loses an edit.
#[derive(Default)]
pub(crate) struct ConfigPane {
    /// Machine › Global config: the global `hack.config.json` rather than a
    /// checkout's. No discovery, trust gate, Git status, CLI check or
    /// Restart; the path is the CLI's own (`file`).
    global: bool,
    /// Set when the pane was parked with a check pending or about to be
    /// queued: `Some(true)` for a legacy file's after-save check.
    recheck: Option<bool>,
    project: Option<InstanceKey>,
    selection: Selection,
    choices: Vec<(String, Selection)>,
    buffers: HashMap<PathBuf, Buffer>,
    file: PathBuf,
    load: Load,
    mode: Mode,
    section: Section,
    issues: Vec<Issue>,
    cli: CliState,
    saved_at: Option<SystemTime>,
    reloaded_at: Option<SystemTime>,
    /// A calm one-line failure for the dock (a write that failed).
    error: Option<String>,
    /// Edits copied to the clipboard by the last Reload.
    copied_edits: bool,
    restarting: bool,
    editor: Option<SourceEditor>,
    /// Line Source should move its cursor to on the next render.
    pending_line: Option<usize>,
    /// The latest disk read. A read result applies only if no read, open or
    /// save started after it.
    disk_epoch: u64,
    revision: u64,
    /// Why the checkout fails the project trust gate, if it does. Config
    /// then shows the file read-only and never saves.
    checkout_untrusted: Option<String>,
    /// The lifecycle step expanded in place, by its path in the draft.
    expanded: Option<JsonPath>,
    step_inputs: Option<lifecycle::StepInputs>,
    /// A rename the draft refused (the name is taken).
    step_error: Option<String>,
    /// Focus the expanded step's Name once its inputs exist.
    focus_step_name: bool,
    add: Option<lifecycle::AddDialog>,
    /// A Hack file opened from the Files panel that isn't the config Hack
    /// reads (a Compose file, or a config file discovery passes over). It is
    /// shown read-only in Source until the user goes back to the config.
    viewing: Option<PathBuf>,
    /// The config Hack read when `viewing` opened, named in its note.
    viewing_reads: Option<PathBuf>,
    /// Inputs of the Settings text and number rows, by key.
    setting_inputs: settings::Inputs,
    /// The Add option popover, while open.
    add_option: Option<settings::AddOption>,
    /// The option just added: tinted, tagged "new", with Remove option.
    new_option: Option<&'static str>,
    /// Focus this option's input once it exists.
    focus_option: Option<&'static str>,
    /// Scroll Settings to this option's group on the next render.
    scroll_option: Option<(&'static str, u8)>,
    settings_scroll: gpui_kit::ScrollHandle,
    /// The global `sessions.mux`, for "Overrides global".
    global_mux: settings::GlobalMux,
    /// Convert to Hack config, for a legacy project.
    convert: convert::Flow,
    /// The open file is a converted project's `hack.project.json`, which
    /// the CLI pins: it is shown read-only (HACK-2905).
    converted: bool,
    /// Not now: Overview's Convert panel is folded to the strip.
    convert_dismissed: bool,
    /// The service row expanded in Services and routes, by name.
    expanded_service: Option<String>,
    service_inputs: Option<services::ServiceInputs>,
    /// Focus the expanded service's Route host (`true`) or Image once its
    /// inputs exist: Edit route or Edit service from the Services tab.
    focus_service: Option<bool>,
    watch: Option<Task<()>>,
    load_task: Option<Task<()>>,
    copies_task: Option<Task<()>>,
    check_task: Option<Task<()>>,
    source_task: Option<Task<()>>,
}

impl ConfigPane {
    pub(crate) fn switch_cli(&mut self, cli: Option<PathBuf>) {
        let buffers = std::mem::take(&mut self.buffers);
        *self = Self {
            global: self.global,
            selection: Selection {
                cli,
                ..Selection::default()
            },
            buffers,
            ..Self::default()
        };
    }

    /// Services and routes shows `name` expanded (Edit service).
    #[cfg(feature = "screenshots")]
    pub(crate) fn edits_service(&self, name: &str) -> bool {
        self.section == Section::Services && self.expanded_service.as_deref() == Some(name)
    }

    pub(crate) fn is_global(&self) -> bool {
        self.global
    }

    /// Set aside the work whose result applies to whichever pane is shown
    /// (CLI checks, the Source debounce, the copies and global reads), so
    /// none of it lands on the other pane. What was pending is remembered
    /// and run again when this pane comes back.
    fn park(&mut self) {
        let checking = matches!(self.cli, CliState::Checking) || self.check_task.is_some();
        if checking || self.source_task.is_some() {
            let legacy_saved = matches!(self.cli, CliState::Checking)
                && self.kind() == DocKind::Legacy
                && self.saved_at.is_some();
            self.recheck = Some(legacy_saved);
        }
        if matches!(self.cli, CliState::Checking) {
            self.cli = CliState::Idle;
        }
        self.check_task = None;
        self.source_task = None;
        self.copies_task = None;
        if matches!(self.global_mux, settings::GlobalMux::Reading(_)) {
            self.global_mux = settings::GlobalMux::Unread;
        }
        // A preview's answer would land on the other pane: ask again.
        if matches!(self.convert, convert::Flow::Checking(_)) {
            self.convert = convert::Flow::Closed;
        }
    }

    /// Which option catalog the Settings form uses.
    fn scope(&self) -> settings_catalog::Scope {
        if self.global {
            settings_catalog::Scope::Global
        } else {
            settings_catalog::Scope::Project
        }
    }

    /// No file is open yet: look again.
    fn retry_open(&self) -> bool {
        self.load_task.is_none()
            && matches!(
                self.load,
                Load::Missing | Load::Unreadable(_) | Load::Conflict(_)
            )
    }

    fn buffer(&self) -> Option<&Buffer> {
        (self.load == Load::Ready)
            .then(|| self.buffers.get(&self.file))
            .flatten()
    }

    fn buffer_mut(&mut self) -> Option<&mut Buffer> {
        if self.load != Load::Ready {
            return None;
        }
        self.buffers.get_mut(&self.file)
    }

    fn tree(&self) -> Option<Result<Node, json::SyntaxError>> {
        self.buffer()?.tree()
    }

    /// Native or legacy, by `schema_version`. While the draft doesn't parse,
    /// the last saved text decides, so a typo doesn't flip the format.
    fn kind(&self) -> DocKind {
        let Some(buffer) = self.buffer() else {
            return DocKind::Legacy;
        };
        match buffer.tree() {
            Some(Ok(root)) => DocKind::detect(&root),
            Some(Err(_)) => {
                json::parse(buffer.base()).map_or(DocKind::Legacy, |root| DocKind::detect(&root))
            }
            None => DocKind::Legacy,
        }
    }

    /// Recompute the fast validation layers after any draft change.
    fn refresh_issues(&mut self) {
        self.revision += 1;
        self.issues = match self.buffer() {
            Some(buffer) if buffer.format() == Format::Json => self.fast_checks(buffer.draft()),
            _ => Vec::new(),
        };
        // A CLI result is about the text it checked: a draft before save or
        // the saved file after. Once the draft changes, it no longer applies
        // and must not keep Save off for a fix.
        self.cli = CliState::Idle;
    }

    fn fast_checks(&self, text: &str) -> Vec<Issue> {
        if self.global {
            validate::check_global(text)
        } else {
            validate::check(text)
        }
    }

    fn all_issues(&self) -> Vec<Issue> {
        let mut issues = self.issues.clone();
        if let CliState::Checked {
            result: CliCheck::Problems(problems),
            ..
        } = &self.cli
        {
            issues.extend(problems.iter().cloned());
        }
        issues
    }

    fn blocks_save(&self) -> bool {
        validate::blocks_save(&self.all_issues())
    }

    fn can_save(&self) -> bool {
        self.buffer().is_some_and(|buffer| {
            buffer.is_dirty()
                && !buffer.read_only()
                && matches!(buffer.phase(), Phase::Dirty)
                && buffer.syntax_error().is_none()
        }) && self.viewing.is_none()
            && !self.blocks_save()
            && self
                .step_inputs
                .as_ref()
                .is_none_or(|inputs| inputs.invalid.is_none())
            // A settings field holding text the draft can't take (not a
            // whole number) keeps Save off until it's fixed or left.
            && self
                .setting_inputs
                .values()
                .all(|input| input.invalid.is_none())
            && self
                .service_inputs
                .as_ref()
                .is_none_or(|inputs| inputs.invalid.is_none())
            && self.cli_settled()
    }

    /// A native draft is saved only after the CLI has answered for this very
    /// text (any edit resets the answer), so a value the local checks can't
    /// judge, such as an unsupported `schema_version`, never reaches disk
    /// unchecked. A legacy file is checked after saving instead.
    fn cli_settled(&self) -> bool {
        // The CLI has no check for the global file; the fast checks cover
        // the options the form writes.
        if self.global {
            return true;
        }
        let native = self
            .buffer()
            .is_some_and(|buffer| buffer.format() == Format::Json)
            && self.kind() == DocKind::Native;
        !native || matches!(self.cli, CliState::Checked { .. })
    }

    fn section_has_error(&self, section: Section) -> bool {
        let Some(Ok(root)) = self.tree() else {
            return false;
        };
        let kind = DocKind::detect(&root);
        self.all_issues().iter().any(|issue| {
            issue.severity == Severity::Error
                && issue.path.as_ref().and_then(|path| path.0.first()).is_some_and(|segment| {
                    matches!(segment, json::Segment::Key(key) if Section::of_key(key, kind) == Some(section))
                })
        })
    }

    fn file_name(&self) -> String {
        self.file
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(CONFIG_FILE)
            .to_owned()
    }

    fn relative_path(&self) -> String {
        let dir = self
            .file
            .parent()
            .and_then(|dir| dir.file_name())
            .and_then(|dir| dir.to_str())
            .unwrap_or(CONFIG_DIR);
        format!("{dir}/{}", self.file_name())
    }
}

/// A sequence for disk reads that outlives any one pane, so a read started
/// for an earlier pane can never match a later one.
fn next_read() -> u64 {
    static READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "screenshots")]
fn config_path(root: &Path) -> PathBuf {
    root.join(CONFIG_DIR).join(CONFIG_FILE)
}

/// The project folder the CLI uses: the one holding `docker-compose.yml`,
/// `.hack` before the older `.dev`; `.hack` when neither has one (a native
/// project, or none yet). Config never falls back to the other folder.
fn project_dir(root: &Path) -> PathBuf {
    [CONFIG_DIR, LEGACY_DIR]
        .into_iter()
        .map(|dir| root.join(dir))
        .find(|dir| dir.join(COMPOSE_FILE).is_file())
        .unwrap_or_else(|| root.join(CONFIG_DIR))
}

/// The config files that project folder can hold, in discovery order: the
/// native `hack.project.json` (only in `.hack`), `hack.config.json`, then
/// `hack.toml`.
fn candidates(root: &Path) -> Vec<(PathBuf, Format)> {
    let dir = project_dir(root);
    let native = dir
        .ends_with(CONFIG_DIR)
        .then(|| (dir.join(PROJECT_FILE), Format::Json));
    native
        .into_iter()
        .chain([
            (dir.join(CONFIG_FILE), Format::Json),
            (dir.join(TOML_FILE), Format::Text),
        ])
        .collect()
}

/// The draft to reuse for this checkout: the one for the file discovery
/// picks now. A draft for a file that discovery no longer picks is kept but
/// not shown; with no file on disk at all, a draft for the first candidate
/// stays (to show it was deleted and offer Recreate).
fn cached_file(root: &Path, cached: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let files: Vec<PathBuf> = candidates(root).into_iter().map(|(file, _)| file).collect();
    match files.iter().find(|file| file.is_file()) {
        Some(active) => cached(active).then(|| active.clone()),
        None => files.into_iter().find(|file| cached(file)),
    }
}

/// The config file discovery picks in `root` now: the first candidate on
/// disk.
fn reads_now(root: &Path) -> Option<PathBuf> {
    candidates(root)
        .into_iter()
        .map(|(file, _)| file)
        .find(|file| file.is_file())
}

/// A Hack file clicked in Files, if it is not the config Hack reads now:
/// Config then shows it read-only instead of editing it.
fn viewed_instead(root: &Path, rel: &str) -> Option<PathBuf> {
    let path = root.join(rel);
    (reads_now(root).as_deref() != Some(path.as_path())).then_some(path)
}

/// Why saving `open` would miss the config the CLI reads now, if it would:
/// the project now conflicts, or another file comes first in discovery. A
/// deleted file with nothing ahead of it may still be recreated.
fn save_blocked_by_discovery(root: &Path, open: &Path) -> Option<String> {
    if let Some(conflict) = native_conflict(root) {
        return Some(format!("{conflict} Nothing was saved."));
    }
    let files: Vec<PathBuf> = candidates(root).into_iter().map(|(file, _)| file).collect();
    // The open file may be written (or recreated) while it is still where
    // discovery looks and nothing ahead of it exists: a lower fallback on
    // disk doesn't matter, since the written file comes first again. The
    // project folder can also have moved, leaving the open file out.
    let rank = files.iter().position(|file| file == open);
    let active_rank = files.iter().position(|file| file.is_file());
    if rank.is_some() && active_rank.is_none_or(|active| Some(active) >= rank) {
        return None;
    }
    let active = match active_rank {
        Some(active) => files[active].clone(),
        None => files
            .iter()
            .find(|file| file.ends_with(CONFIG_FILE))?
            .clone(),
    };
    (active != open).then(|| {
        let name = |path: &Path| {
            path.strip_prefix(root)
                .unwrap_or(path)
                .display()
                .to_string()
        };
        if active.is_file() {
            format!(
                "{} now comes first, so Hack reads it instead of {}. Nothing was saved; your edits are kept. Reopen Config to edit {}.",
                name(&active),
                name(open),
                name(&active)
            )
        } else {
            format!(
                "Hack now looks for {} instead of {}. Nothing was saved; your edits are kept. Reopen Config to create it.",
                name(&active),
                name(open)
            )
        }
    })
}

/// Open the first config file that exists. With none, the Missing result
/// names `hack.config.json` in the project folder.
/// The CLI's input-family rule (`inspectProjectInputsAtRoot`): a native
/// `.hack/hack.project.json` beside any legacy input (`docker-compose.yml`,
/// `hack.config.json` or `hack.toml` in `.hack` or `.dev`) is a conflict, and
/// the CLI refuses the project rather than choosing. Config refuses too.
/// Presence is anything at the name, a link included (lstat).
fn native_conflict(root: &Path) -> Option<String> {
    let present = |path: &Path| std::fs::symlink_metadata(path).is_ok();
    let config = root.join(CONFIG_DIR).join(CONFIG_FILE);
    // The native marker: `hack.project.json`, or (since the CLI reads
    // `schema_version`) a `hack.config.json` whose JSON object has one.
    let project = present(&root.join(CONFIG_DIR).join(PROJECT_FILE));
    let config_native = !project && schema_versioned(&config);
    if !project && !config_native {
        return None;
    }
    let native = if project { PROJECT_FILE } else { CONFIG_FILE };
    let legacy: Vec<String> = [CONFIG_DIR, LEGACY_DIR]
        .into_iter()
        .flat_map(|dir| {
            [COMPOSE_FILE, CONFIG_FILE, TOML_FILE]
                .into_iter()
                .map(move |name| format!("{dir}/{name}"))
        })
        .filter(|relative| !(config_native && root.join(relative) == config))
        .filter(|relative| present(&root.join(relative)))
        .collect();
    (!legacy.is_empty()).then(|| {
        format!(
            "{CONFIG_DIR}/{native} sits beside {}. Hack won't pick one; keep the native file or the older ones.",
            legacy.join(", ")
        )
    })
}

/// A regular file whose JSON is an object with a top-level `schema_version`,
/// read the way the CLI and desktop discovery read it. Read like the editor
/// reads (no-follow, regular files up to the size limit); anything it
/// refuses isn't treated as native.
fn schema_versioned(path: &Path) -> bool {
    disk::read(path)
        .ok()
        .and_then(|state| match state {
            disk::DiskState::Present { bytes, .. } => String::from_utf8(bytes).ok(),
            disk::DiskState::Missing => None,
        })
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| {
            value
                .as_object()
                .map(|object| object.contains_key("schema_version"))
        })
        .unwrap_or(false)
}

fn open_file(root: &Path) -> (PathBuf, Result<Buffer, OpenError>) {
    for (path, format) in candidates(root) {
        match Buffer::open(&path, format) {
            Err(OpenError::Missing) => {}
            other => return (path, other),
        }
    }
    (project_dir(root).join(CONFIG_FILE), Err(OpenError::Missing))
}

impl HackApp {
    pub(crate) fn sync_config_tab(&mut self, cx: &mut Context<Self>) {
        // Global config is open; the project pane is parked until it closes.
        if self.config.global {
            return;
        }
        if self.tab != TAB || !self.live {
            self.config.watch = None;
            return;
        }
        let Some((root, native)) = self.selected_root() else {
            return;
        };
        let key = self.model.selected_key();
        let cli = self
            .source
            .cli_choice()
            .and_then(|choice| choice.selected.map(|install| install.path));
        if self.config.project != key || self.config.selection.cli != cli {
            #[cfg(hack_terminal)]
            self.collapse_detail_terminal(cx);
            let branch = key.as_ref().and_then(|key| key.branch.clone());
            let buffers = std::mem::take(&mut self.config.buffers);
            let mode = self.config.mode;
            self.config = ConfigPane {
                project: key,
                selection: Selection {
                    cli,
                    root,
                    branch,
                    native,
                },
                buffers,
                mode,
                ..ConfigPane::default()
            };
            self.open_config(cx);
            self.load_config_copies(cx);
        } else if (self.config.load == Load::Loading || self.config.retry_open())
            && self.config.load_task.is_none()
        {
            self.open_config(cx);
        }
        self.watch_config(cx);
    }

    fn load_config_copies(&mut self, cx: &mut Context<Self>) {
        let root = self.config.selection.root.clone();
        let cli = self.config.selection.cli.clone();
        let native = self.config.selection.native;
        let epoch = self.model.source_epoch();
        let source = self.source.pinned().unwrap_or_else(|| self.source.clone());
        self.config.copies_task = Some(cx.spawn(async move |this, cx| {
            let copies = cx
                .background_executor()
                .spawn(async move { source.copies(&root, false) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.model.source_epoch() != epoch {
                    return;
                }
                app.config.copies_task = None;
                if let Ok(report) = copies {
                    app.config.choices = report
                        .copies
                        .into_iter()
                        .map(|copy| {
                            let label = copy.branch.unwrap_or_else(|| copy.checkout.name.clone());
                            (
                                label,
                                Selection {
                                    cli: cli.clone(),
                                    root: PathBuf::from(copy.checkout.root),
                                    branch: copy.instance,
                                    native,
                                },
                            )
                        })
                        .collect();
                }
                cx.notify();
            });
        }));
    }

    /// Apply the project trust gate to the checkout being edited (the same
    /// gate every other project action uses) and mark the open file
    /// read-only while it fails.
    fn refresh_checkout_trust(&mut self) {
        // The global file belongs to no checkout: only the file's own
        // access checks (owner, permissions, links) apply.
        if self.config.global {
            self.config.checkout_untrusted = None;
            return;
        }
        let source = self.source.pinned().unwrap_or_else(|| self.source.clone());
        // Recreating a deleted file, or repairing one whose disk copy no
        // longer marks a native project (broken, or saved without
        // schema_version), skips only the CLI-selection check: the marker
        // is the file being fixed. Ownership and permissions still apply.
        let repairing = self
            .config
            .buffer()
            .is_some_and(|buffer| buffer.recreating() || buffer.base_unmarked());
        let verdict = source
            .config_trust(&self.config.selection.root, repairing)
            .err();
        self.config.checkout_untrusted = verdict.clone();
        // A file opened from Files that Hack doesn't read is only looked at.
        let viewing = self.config.viewing.is_some();
        // Until HACK-2905 is fixed, a converted project's file must not
        // change: the real CLI refuses `hack up` and Undo after any change,
        // even the same valid edit written in place (same inode). So it is
        // never saved; Undo conversion is the way back.
        let converted = self.config.file.ends_with(PROJECT_FILE)
            && hack_desktop_core::config_edit::convert::converted(&self.config.selection.root);
        self.config.converted = converted;
        if let Some(buffer) = self.config.buffer_mut() {
            buffer.set_read_only(verdict.is_some() || viewing || converted);
        }
    }

    /// Read the selected checkout's config file. A draft already open for the
    /// file is kept and compared with the disk instead.
    fn open_config(&mut self, cx: &mut Context<Self>) {
        let root = self.config.selection.root.clone();
        if !self.live || root.as_os_str().is_empty() {
            return;
        }
        if self.config.global {
            self.open_global_file(cx);
            return;
        }
        // The conflict probe reads files, so it runs off the UI thread.
        // Meanwhile no earlier draft stays editable under the new
        // selection; a retry keeps showing No config, Can't read or the
        // conflict until it finds something else.
        if !self.config.retry_open() {
            self.config.load = Load::Loading;
            self.config.editor = None;
        }
        let selection = self.config.selection.clone();
        self.config.load_task = Some(cx.spawn(async move |this, cx| {
            let conflict = cx
                .background_executor()
                .spawn(async move { native_conflict(&root) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.config.selection != selection {
                    return;
                }
                app.config.load_task = None;
                if let Some(conflict) = conflict {
                    app.config.load = Load::Conflict(conflict);
                    app.config.editor = None;
                } else {
                    app.open_config_file(cx);
                }
                cx.notify();
            });
        }));
    }

    /// Global config: reuse the open draft, else read the file at the CLI's
    /// global path. There is nothing to discover and nothing to conflict.
    fn open_global_file(&mut self, cx: &mut Context<Self>) {
        let file = self.config.file.clone();
        self.config
            .buffers
            .retain(|_, buffer| buffer.is_dirty() || !buffer.moved());
        if let Some(buffer) = self.config.buffers.get_mut(&file) {
            buffer.recheck_access();
            self.note_draft_owner(&file);
            self.config.load = Load::Ready;
            self.config.editor = None;
            self.config.refresh_issues();
            self.check_config_disk(cx);
            return;
        }
        if !self.config.retry_open() {
            self.config.load = Load::Loading;
        }
        self.config.disk_epoch = next_read();
        let selection = self.config.selection.clone();
        self.config.load_task = Some(cx.spawn(async move |this, cx| {
            let opened = cx
                .background_executor()
                .spawn(async move {
                    let result = Buffer::open(&file, Format::Json);
                    (file, result)
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if !app.config.global || app.config.selection != selection {
                    return;
                }
                app.config.load_task = None;
                app.settle_open(opened, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Open the config once no conflict blocks it: reuse an open draft for
    /// the file, else read it in the background.
    fn open_config_file(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.config.viewing.clone() {
            self.open_viewed(path, cx);
            return;
        }
        let root = self.config.selection.root.clone();
        // A clean draft for a link that now leads elsewhere is simply read
        // again; a dirty one stays, and its dock offers Reopen.
        self.config
            .buffers
            .retain(|_, buffer| buffer.is_dirty() || !buffer.moved());
        if let Some(file) = cached_file(&root, |file| self.config.buffers.contains_key(file)) {
            if let Some(buffer) = self.config.buffers.get_mut(&file) {
                buffer.recheck_access();
            }
            self.note_draft_owner(&file);
            self.config.file = file;
            self.config.load = Load::Ready;
            self.config.editor = None;
            self.refresh_checkout_trust();
            self.config.refresh_issues();
            // The CLI answer was reset with the issues; ask again, or a
            // restored native draft could never be saved.
            self.queue_config_check(cx);
            self.check_config_disk(cx);
            self.read_changes(cx);
            return;
        }
        // A retry keeps showing No config or Can't read until it finds one.
        if !self.config.retry_open() {
            self.config.load = Load::Loading;
        }
        self.config.disk_epoch = next_read();
        let selection = self.config.selection.clone();
        self.config.load_task = Some(cx.spawn(async move |this, cx| {
            let opened = cx
                .background_executor()
                .spawn(async move { open_file(&root) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.config.selection != selection {
                    return;
                }
                app.config.load_task = None;
                app.settle_open(opened, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn settle_open(
        &mut self,
        opened: (PathBuf, Result<Buffer, OpenError>),
        cx: &mut Context<Self>,
    ) {
        let (file, result) = opened;
        self.config.file = file.clone();
        self.config.editor = None;
        match result {
            Ok(buffer) => {
                self.note_draft_owner(&file);
                self.config.buffers.insert(file, buffer);
                self.config.load = Load::Ready;
                self.refresh_checkout_trust();
                self.config.refresh_issues();
                if !self.config.global {
                    self.queue_config_check(cx);
                    self.read_changes(cx);
                }
            }
            Err(OpenError::Missing) => self.config.load = Load::Missing,
            Err(OpenError::NotText) => {
                self.config.load = Load::Unreadable(format!(
                    "{} isn't a text file Hack can read.",
                    self.config.file_name()
                ));
            }
            Err(OpenError::Refused(why)) => {
                self.config.load = Load::Unreadable(format!(
                    "{} {why}, so Hack won't open it.",
                    self.config.file_name()
                ));
            }
            Err(OpenError::Io(_)) => {
                self.config.load = Load::Unreadable(format!(
                    "Hack couldn't read {}. Check the folder's permissions.",
                    self.config.file_name()
                ));
            }
        }
    }

    /// Compare the open file with the disk now (on focus, on a timer and
    /// before saving), off the UI thread.
    fn check_config_disk(&mut self, cx: &mut Context<Self>) {
        let Some(buffer) = self.config.buffer() else {
            return;
        };
        let path = buffer.path().to_owned();
        let epoch = next_read();
        self.config.disk_epoch = epoch;
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn({
                    let path = path.clone();
                    async move { disk::read(&path) }
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                let pane = &mut app.config;
                if pane.disk_epoch != epoch || pane.file != path {
                    return;
                }
                let Ok(state) = read else {
                    return;
                };
                let Some(buffer) = pane.buffer_mut() else {
                    return;
                };
                match buffer.observe(state) {
                    DiskCheck::Unchanged => return,
                    DiskCheck::Reloaded => {
                        pane.reloaded_at = Some(SystemTime::now());
                        pane.saved_at = None;
                        pane.copied_edits = false;
                        pane.refresh_issues();
                        app.queue_config_check(cx);
                    }
                    DiskCheck::Conflict | DiskCheck::Deleted => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn watch_config(&mut self, cx: &mut Context<Self>) {
        if self.config.watch.is_some() {
            return;
        }
        // Each pane keeps its own watch; it acts only while its pane is the
        // one shown.
        let global = self.config.global;
        self.config.watch = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(WATCH_EVERY).await;
                let Ok(open) = this.update(cx, |app, cx| {
                    let visible = app.config.global == global
                        && if global {
                            app.pane == crate::doctor_view::Pane::Configuration
                        } else {
                            app.tab == TAB && app.pane == crate::doctor_view::Pane::Project
                        };
                    if visible {
                        if app.config.retry_open() {
                            // The file may have appeared or become readable.
                            app.open_config(cx);
                        } else {
                            app.check_config_disk(cx);
                        }
                    }
                    visible
                }) else {
                    break;
                };
                if !open {
                    continue;
                }
            }
        }));
    }

    /// Files panel: a Hack file opens in Config › Source. The config Hack
    /// reads opens as the editable draft; any other Hack file (Compose, or a
    /// config discovery passes over) is shown read-only, with a way back.
    /// Returns false when the file belongs to a checkout Config can't show,
    /// so the caller can open it elsewhere.
    pub(crate) fn open_hack_file(
        &mut self,
        root: &Path,
        rel: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        self.set_tab(TAB, cx);
        if self.config_root().as_deref() != Some(root) {
            let choice = self
                .config
                .choices
                .iter()
                .find(|(_, choice)| choice.root == root)
                .map(|(_, choice)| choice.clone());
            match choice {
                Some(choice) => self.select_config_target(choice, cx),
                None => return false,
            }
        }
        let viewing = viewed_instead(root, rel);
        self.config.mode = Mode::Source;
        self.config.viewing_reads = reads_now(root);
        // Reopen when the role changes, or when the clicked file isn't the
        // one shown (say hack.config.json appeared while hack.toml was open).
        if self.config.viewing != viewing || self.config.file != root.join(rel) {
            self.config.viewing = viewing;
            self.config.editor = None;
            self.open_config(cx);
        }
        cx.notify();
        true
    }

    /// Leave a viewed file for the config Hack reads.
    fn close_viewed(&mut self, cx: &mut Context<Self>) {
        if self.config.viewing.take().is_some() {
            self.config.editor = None;
            self.open_config(cx);
        }
        cx.notify();
    }

    /// Show a viewed file: the draft already open for it if there is one
    /// (it may hold edits from when Hack read it), else read it.
    fn open_viewed(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.config.buffers.contains_key(&path) {
            self.config.file = path;
            self.config.load = Load::Ready;
            self.config.editor = None;
            self.refresh_checkout_trust();
            self.config.refresh_issues();
            self.check_config_disk(cx);
            self.read_changes(cx);
            return;
        }
        self.config.load = Load::Loading;
        self.config.disk_epoch = next_read();
        let selection = self.config.selection.clone();
        self.config.load_task = Some(cx.spawn(async move |this, cx| {
            let opened = cx
                .background_executor()
                .spawn({
                    let path = path.clone();
                    async move {
                        // Read-only is about the file's role, not its
                        // format: JSON stays JSON, so it is parsed and
                        // checked if it later becomes the config Hack reads.
                        let format = if path.extension().is_some_and(|ext| ext == "json") {
                            Format::Json
                        } else {
                            Format::Text
                        };
                        let result = Buffer::open(&path, format);
                        (path, result)
                    }
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.config.selection != selection
                    || app.config.viewing.as_deref() != Some(opened.0.as_path())
                {
                    return;
                }
                app.config.load_task = None;
                app.settle_open(opened, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The checkout Config edits, once one is chosen.
    pub(crate) fn config_root(&self) -> Option<PathBuf> {
        let root = &self.config.selection.root;
        (!root.as_os_str().is_empty()).then(|| root.clone())
    }

    /// Hack files not committed in the checkout Config edits.
    fn config_not_committed(&self) -> usize {
        self.changes.count_for(&self.config.selection.root)
    }

    /// Whether the open file is committed, once Git status is in.
    fn config_file_committed(&self) -> Option<bool> {
        let root = &self.config.selection.root;
        let changes = self.changes_for(root)?.as_ref().ok()?;
        let file = self.config.file.strip_prefix(root).ok()?;
        Some(
            !changes
                .files
                .iter()
                .any(|changed| Path::new(changed.path.trim_start_matches("./")) == file),
        )
    }

    /// The Config tab's tag: open Config › Not committed.
    pub(crate) fn show_not_committed(&mut self, cx: &mut Context<Self>) {
        // The count is for the checkout the window is about; show that one,
        // even if Config last showed another.
        let counted = self.changes_root();
        self.set_tab(TAB, cx);
        if let Some(counted) = counted
            && self.config_root().as_ref() != Some(&counted)
            && let Some((_, choice)) = self
                .config
                .choices
                .iter()
                .find(|(_, choice)| choice.root == counted)
                .cloned()
        {
            self.select_config_target(choice, cx);
        }
        self.config.section = Section::NotCommitted;
        if self.config.mode == Mode::Source {
            self.config.mode = Mode::Form;
        }
        self.read_changes(cx);
        cx.notify();
    }

    /// Env › Review in Config: show Config for `root`, the checkout whose
    /// draft Env just patched, even if Config last showed another.
    pub(crate) fn review_config_draft(&mut self, root: &Path, cx: &mut Context<Self>) {
        self.set_tab(TAB, cx);
        if self.config.selection.root != root {
            let choice = self
                .config
                .choices
                .iter()
                .find(|(_, choice)| choice.root == root)
                .map(|(_, choice)| choice.clone())
                .unwrap_or_else(|| Selection {
                    root: root.to_path_buf(),
                    ..self.config.selection.clone()
                });
            self.select_config_target(choice, cx);
        } else if self.config.viewing.is_some() {
            // A file opened read-only from Files is on screen: go back to
            // the config, which reuses the patched draft.
            self.config.viewing = None;
            self.config.viewing_reads = None;
            self.config.editor = None;
            self.open_config(cx);
        }
        cx.notify();
    }

    fn select_config_target(&mut self, selection: Selection, cx: &mut Context<Self>) {
        if self.config.selection == selection || self.config.restarting {
            return;
        }
        self.config.selection = selection;
        // A preview (or one being asked for) describes the checkout it was
        // made for; Convert must never run it against another.
        self.config.convert = convert::Flow::Closed;
        self.config.viewing = None;
        self.config.editor = None;
        self.config.saved_at = None;
        self.config.reloaded_at = None;
        self.config.error = None;
        self.config.cli = CliState::Idle;
        self.open_config(cx);
        // Git status belongs to the checkout, not its config: read it now,
        // even when this checkout has no config Hack can open.
        self.read_changes(cx);
    }

    /// Apply a change to the draft, then re-run the fast checks.
    fn edit_config(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Buffer)) {
        let Some(buffer) = self.config.buffer_mut() else {
            return;
        };
        change(buffer);
        self.config.saved_at = None;
        self.config.copied_edits = false;
        self.config.error = None;
        self.config.refresh_issues();
        self.queue_config_check(cx);
        cx.notify();
    }

    /// Ask the CLI about a native draft once typing settles. A legacy project
    /// has no pre-save check; it is checked right after save.
    fn queue_config_check(&mut self, cx: &mut Context<Self>) {
        self.config.check_task = None;
        let Some(buffer) = self.config.buffer() else {
            return;
        };
        if !self.live
            || self.config.global
            || self.config.viewing.is_some()
            || buffer.format() != Format::Json
            || self.config.kind() != DocKind::Native
            || validate::blocks_save(&self.config.issues)
        {
            return;
        }
        let text = buffer.draft().to_owned();
        let file = buffer.path().to_owned();
        let revision = self.config.revision;
        let source = self.source.pinned().unwrap_or_else(|| self.source.clone());
        self.config.check_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_DEBOUNCE).await;
            let _ = this.update(cx, |app, cx| {
                if app.config.revision == revision {
                    app.config.cli = CliState::Checking;
                    cx.notify();
                }
            });
            let result = cx
                .background_executor()
                .spawn(async move { source.config_check_draft(&file, &text) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.config.revision != revision {
                    return;
                }
                app.config.cli = CliState::Checked {
                    at: SystemTime::now(),
                    result,
                };
                cx.notify();
            });
        }));
    }

    fn check_saved_checkout(&mut self, cx: &mut Context<Self>) {
        let root = self.config.selection.root.clone();
        let revision = self.config.revision;
        let source = self.source.pinned().unwrap_or_else(|| self.source.clone());
        self.config.cli = CliState::Checking;
        self.config.check_task = Some(cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { source.config_check_checkout(&root) })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.config.revision != revision {
                    return;
                }
                app.config.cli = CliState::Checked {
                    at: SystemTime::now(),
                    result,
                };
                cx.notify();
            });
        }));
    }

    fn save_config(&mut self, cx: &mut Context<Self>) {
        // The checkout may have changed since it was opened.
        self.refresh_checkout_trust();
        if let Some(why) = self.config.checkout_untrusted.clone() {
            self.config.error = Some(format!("Hack won't save in this checkout: {why}."));
            cx.notify();
            return;
        }
        // Source's checks wait for typing to pause; Save never does.
        if let Some(buffer) = self.config.buffer()
            && buffer.format() == Format::Json
        {
            self.config.issues = self.config.fast_checks(buffer.draft());
        }
        if !self.live || !self.config.can_save() {
            cx.notify();
            return;
        }
        // Discovery may have moved on since the file was opened (another
        // config appeared, or the project now conflicts); a save would then
        // change a file the CLI doesn't read. The draft is kept.
        if let Some(open) = self.config.buffer().map(|buffer| buffer.path().to_owned())
            && !self.config.global
            && let Some(why) = save_blocked_by_discovery(&self.config.selection.root, &open)
        {
            self.config.error = Some(why);
            cx.notify();
            return;
        }
        let legacy = self.config.kind() == DocKind::Legacy;
        let Some(buffer) = self.config.buffer_mut() else {
            return;
        };
        // The write is one small file: temp file, fsync, rename.
        let result = buffer.save();
        self.config.disk_epoch = next_read();
        self.config.error = None;
        match result {
            Ok(Saved::Written { verified: false }) => {
                // Another writer raced the save, or the file couldn't be read
                // back. The draft keeps the edits; the dock says what's next.
                self.config.refresh_issues();
                self.queue_config_check(cx);
                if self
                    .config
                    .buffer()
                    .is_some_and(|buffer| buffer.phase() == Phase::Clean)
                {
                    self.config.error = Some(format!(
                        "Saved, but Hack couldn't read {} back to confirm it.",
                        self.config.file_name()
                    ));
                }
            }
            Ok(Saved::Written { verified: true }) => {
                self.config.saved_at = Some(SystemTime::now());
                self.config.reloaded_at = None;
                self.config.refresh_issues();
                if self.config.global {
                    // Nothing to check against: the CLI reads the global
                    // file when a command next needs it.
                } else if legacy {
                    self.read_changes(cx);
                    self.check_saved_checkout(cx);
                } else {
                    self.read_changes(cx);
                    self.queue_config_check(cx);
                }
            }
            Ok(Saved::Unchanged) => {
                self.config.refresh_issues();
                self.queue_config_check(cx);
            }
            Err(SaveError::Conflict | SaveError::Deleted) => {}
            Err(SaveError::ReadOnly) => {
                self.config.error = Some("This checkout is read-only. Nothing was saved.".into());
            }
            Err(SaveError::Untrusted(why)) => {
                self.config.error = Some(format!("Hack won't save this file: {why}."));
            }
            Err(SaveError::Invalid(error)) => {
                self.config.error = Some(format!("{error} Nothing was saved."));
            }
            Err(SaveError::Moved) => {
                self.config.error = Some(format!(
                    "{} now points to a different file. Nothing was saved.",
                    self.config.file_name()
                ));
            }
            Err(SaveError::TooLarge) => {
                self.config.error = Some(format!(
                    "This draft is over 4 MiB, larger than Hack can open {} again. Nothing was saved.",
                    self.config.file_name()
                ));
            }
            Err(SaveError::Write(_)) => {
                self.config.error = Some(format!(
                    "Hack couldn't write {}. The file on disk is unchanged.",
                    self.config.file_name()
                ));
            }
        }
        cx.notify();
    }

    /// Load the file a re-pointed link now leads to. The edits made to the
    /// old file are copied to the clipboard as a patch first.
    fn reopen_moved_config(&mut self, cx: &mut Context<Self>) {
        let file = self.config.file.clone();
        if let Some(buffer) = self.config.buffers.remove(&file)
            && buffer.is_dirty()
        {
            cx.write_to_clipboard(ClipboardItem::new_string(buffer.edits_as_patch()));
            self.config.copied_edits = true;
        }
        // The dock then says "Reloaded … · your edits were copied as a patch".
        self.config.reloaded_at = Some(SystemTime::now());
        self.config.error = None;
        self.config.editor = None;
        self.open_config(cx);
        cx.notify();
    }

    fn restart_config(&mut self, cx: &mut Context<Self>) {
        if !self.live || self.config.restarting {
            return;
        }
        let root = self.config.selection.root.clone();
        let target = ConfigTarget {
            branch: self.config.selection.branch.clone(),
            overlay: None,
        };
        let source = self.source.pinned().unwrap_or_else(|| self.source.clone());
        let selection = self.config.selection.clone();
        let native = selection.native;
        let epoch = self.model.source_epoch();
        self.config.restarting = true;
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    if native {
                        // Keep the native backend, as the header's Restart does.
                        source
                            .act(
                                &root,
                                true,
                                target.branch.as_deref(),
                                hack_desktop_core::state::Action::Restart,
                            )
                            .map(|_| ())
                    } else {
                        source.config_restart(&root, &target).map(|_| ())
                    }
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                if app.model.source_epoch() != epoch {
                    return;
                }
                // The project's pane, even while Global config is open.
                let pane = app.project_pane();
                if pane.selection != selection {
                    return;
                }
                pane.restarting = false;
                if outcome.is_ok() {
                    pane.saved_at = None;
                    app.refresh_now_async(cx);
                } else {
                    pane.error =
                        Some("Restart failed. Check the instance's status and try again.".into());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Move to the first problem: its section in Form, its line in Source.
    fn show_config_issue(&mut self, cx: &mut Context<Self>) {
        let issues = self.config.all_issues();
        let Some(issue) = issues
            .iter()
            .find(|issue| issue.severity == Severity::Error)
        else {
            return;
        };
        let kind = self.config.kind();
        if let Some(json::Segment::Key(key)) = issue.path.as_ref().and_then(|path| path.0.first())
            && let Some(section) = Section::of_key(key, kind)
        {
            self.config.section = section;
        }
        if self.config.mode == Mode::Source || issue.path.is_none() {
            self.config.mode = Mode::Source;
            self.config.pending_line = issue.line;
        }
        cx.notify();
    }

    fn open_config_source_at(&mut self, line: Option<usize>, cx: &mut Context<Self>) {
        self.config.mode = Mode::Source;
        self.config.pending_line = line;
        cx.notify();
    }

    /// Which checkout Config shows. The header shows it on the Config tab
    /// when a worktree has no instance yet, since the instance switcher only
    /// lists instances.
    pub(crate) fn config_checkout_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let pane = &self.config;
        let name = pane
            .choices
            .iter()
            .find(|(_, choice)| {
                choice.root == pane.selection.root && choice.branch == pane.selection.branch
            })
            .map(|(name, _)| name.clone())
            .or_else(|| pane.selection.branch.clone())
            .unwrap_or_else(|| "main".into());
        let choices = if pane.choices.is_empty() {
            vec![("main".into(), pane.selection.clone())]
        } else {
            pane.choices.clone()
        };
        let view = cx.entity().downgrade();
        Button::new("config-checkout")
            .outline()
            .label(format!("Viewing as   {name}  ⌄"))
            .dropdown_menu(move |mut menu, _, _| {
                for (label, value) in &choices {
                    let view = view.clone();
                    let value = value.clone();
                    menu =
                        menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, _, cx| {
                            let _ = view
                                .update(cx, |app, cx| app.select_config_target(value.clone(), cx));
                        }));
                }
                menu
            })
            .into_any_element()
    }

    pub(crate) fn config_view(
        &mut self,
        ui: &Ui,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Not committed is Git status, not the config: it shows even when
        // there is no config yet, it can't be read, or it conflicts.
        let changes_only = self.config.section == Section::NotCommitted
            && !matches!(self.config.load, Load::Ready | Load::Loading);
        let body = match self.config.load.clone() {
            _ if changes_only => div()
                .id("config-not-committed")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(space::S7)
                .pt(space::S7)
                .child(self.config_changes(ui, cx))
                .into_any_element(),
            Load::Loading => config_loading(&self.instance_label(), ui),
            Load::Missing => self.config_missing(ui, cx),
            Load::Conflict(message) => {
                state_block("Two config files", "Hack config can't be chosen", ui)
                    .child(error_line(message, ui))
                    .child(muted("Running copies keep the last good config.", ui))
                    .into_any_element()
            }
            Load::Unreadable(message) => state_block("Can't read", "Hack config can't be read", ui)
                .child(error_line(message, ui))
                .child(muted("Running copies keep the last good config.", ui))
                .into_any_element(),
            Load::Ready => self.config_ready(ui, window, cx),
        };
        let dialog = self.config_add_dialog(ui, cx);
        div()
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .children(dialog)
            .child(self.config_sections(ui, cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(body)
                    .children(self.config_dock(ui, cx)),
            )
            .into_any_element()
    }

    fn instance_label(&self) -> String {
        self.config
            .selection
            .branch
            .clone()
            .unwrap_or_else(|| "main".into())
    }

    fn config_sections(&self, ui: &Ui, cx: &mut Context<Self>) -> AnyElement {
        let pane = &self.config;
        let source = pane.mode == Mode::Source;
        let tree = pane.tree();
        let lines = match (&tree, pane.buffer()) {
            (Some(Ok(root)), Some(buffer)) => sections::start_lines(buffer.draft(), root),
            _ => Vec::new(),
        };
        let cursor_section = (source && pane.editor.is_some())
            .then(|| self.config_cursor_section(cx))
            .flatten();
        let legacy = pane.kind() == DocKind::Legacy;
        let not_committed = self.config_not_committed();
        let row = |section: Section, glyph: Glyph, meta: Option<String>, ui: &Ui| {
            let selected = if source {
                cursor_section.unwrap_or(pane.section) == section
            } else {
                pane.section == section
            };
            let error = pane.section_has_error(section);
            div()
                .id(SharedString::from(format!(
                    "config-section-{}",
                    section.title()
                )))
                .h(px(28.))
                .px(space::S4)
                .flex()
                .items_center()
                .gap(space::S4)
                .rounded(px(4.))
                .cursor_pointer()
                .when(selected, |d| d.bg(ui.p.selection))
                .when(!selected, |d| d.hover(|d| d.bg(ui.p.surface_1)))
                .child(icon(glyph, px(14.), ui.p.text_secondary))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .type_step(if selected {
                            text::BODY_STRONG
                        } else {
                            text::BODY
                        })
                        .text_color(ui.p.text_primary)
                        .child(section.title()),
                )
                .when(error, |d| {
                    d.child(div().size(px(8.)).rounded_full().bg(ui.p.states.failed.dot))
                })
                .children(meta.map(|meta| {
                    div()
                        .type_step(text::SMALL)
                        .text_color(ui.p.text_muted)
                        .child(meta)
                }))
        };
        let line_of = |section: Section| {
            lines
                .iter()
                .find(|(known, _)| *known == section)
                .map(|(_, line)| *line)
        };
        let mut list = div()
            .w(SECTION_LIST_W)
            .flex_shrink_0()
            .h_full()
            .flex()
            .flex_col()
            .gap(space::S2)
            .px(space::S4)
            .py(space::S4)
            .hairline_r(ui.p.border)
            .child(
                div()
                    .px(space::S4)
                    .pb(space::S2)
                    .type_step(text::SMALL_STRONG)
                    .text_color(ui.p.text_muted)
                    .child("Project config"),
            );
        for (section, glyph) in [
            (Section::Overview, Glyph::Layers),
            (Section::Services, Glyph::Container),
            (Section::Lifecycle, Glyph::Restart),
            (Section::Settings, Glyph::ListFilter),
            (Section::Requirements, Glyph::Key),
        ] {
            let meta = if section == Section::Services && legacy && source {
                Some("compose".to_owned())
            } else if source {
                line_of(section).map(|line| format!("line {line}"))
            } else {
                None
            };
            let line = line_of(section);
            list = list.child(row(section, glyph, meta, ui).on_click(cx.listener(
                move |app, _, _, cx| {
                    app.config.section = section;
                    if app.config.mode == Mode::Source {
                        app.config.pending_line = line;
                    }
                    cx.notify();
                },
            )));
        }
        list = list
            .child(div().my(space::S4).mx(space::S4).h(px(1.)).bg(ui.p.border))
            .child(
                row(
                    Section::NotCommitted,
                    Glyph::FileText,
                    (not_committed > 0).then(|| not_committed.to_string()),
                    ui,
                )
                .on_click(cx.listener(|app, _, _, cx| {
                    app.config.section = Section::NotCommitted;
                    app.config.mode = Mode::Form;
                    cx.notify();
                })),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("config-env-values")
                    .h(px(28.))
                    .px(space::S4)
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|d| d.bg(ui.p.surface_1))
                    .child(icon(Glyph::ExternalLink, px(14.), ui.p.text_secondary))
                    .child(
                        div()
                            .flex_1()
                            .type_step(text::BODY)
                            .text_color(ui.p.text_primary)
                            .child("Env values"),
                    )
                    .child(icon(Glyph::ChevronRight, px(14.), ui.p.text_muted))
                    .on_click(cx.listener(|app, _, _, cx| app.set_tab(ENV_TAB, cx))),
            );
        list.into_any_element()
    }

    /// The section under the Source cursor.
    fn config_cursor_section(&self, cx: &Context<Self>) -> Option<Section> {
        let editor = self.config.editor.as_ref()?;
        let position = editor.state.read(cx).cursor_position();
        let text = &editor.text;
        let offset = json::line_start(text, position.line as usize + 1)
            + text[json::line_start(text, position.line as usize + 1)..]
                .chars()
                .take(position.character as usize)
                .map(char::len_utf8)
                .sum::<usize>();
        let root = json::parse(text).ok()?;
        sections::at_offset(&root, offset)
    }

    fn config_ready(&mut self, ui: &Ui, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let bar = self.config_bar(ui, cx);
        let read_only = self.config.buffer().is_some_and(Buffer::read_only);
        let body = if self.config.convert.is_open() {
            self.convert_view(ui, cx)
        } else if self.config.mode == Mode::Source {
            self.config_source(ui, window, cx)
        } else {
            self.config_form(ui, window, cx)
        };
        let strip = self.convert_strip(ui, cx);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .px(space::S7)
            .child(bar)
            .when(self.config.global, |d| d.child(self.global_path_line(ui)))
            .children(strip)
            .when_some(self.viewed_note(ui, cx), |d, note| d.child(note))
            .when(
                read_only && self.config.viewing.is_none() && self.config.converted,
                |d| d.child(self.converted_note(ui, cx)),
            )
            .when(read_only && self.config.viewing.is_none() && !self.config.converted, |d| {
                let reason = self
                    .config
                    .checkout_untrusted
                    .as_deref()
                    .or_else(|| self.config.buffer().and_then(Buffer::untrusted));
                let note = match reason {
                    Some(why) => format!(
                        "Hack won't save this file: {why}. You can look, copy and open it in your editor."
                    ),
                    None if self.config.global => {
                        "This file is read-only. You can look, copy and open it, but not save."
                            .to_owned()
                    }
                    None => "This checkout is read-only. You can look, copy and open files, but not save."
                        .to_owned(),
                };
                d.child(muted(note, ui).pb(space::S4))
            })
            .child(div().flex().flex_col().flex_1().min_h_0().pb(space::S7).child(body))
            .into_any_element()
    }

    /// Above a file opened from Files that Hack doesn't read: say so, name
    /// the file Hack does read, and go back to it.
    fn viewed_note(&self, ui: &Ui, cx: &mut Context<Self>) -> Option<AnyElement> {
        let viewing = self.config.viewing.as_ref()?;
        let root = &self.config.selection.root;
        let name = |path: &Path| {
            path.strip_prefix(root)
                .unwrap_or(path)
                .display()
                .to_string()
        };
        let active = self.config.viewing_reads.clone();
        let note = match &active {
            Some(active) => format!(
                "{} is shown read-only: Hack reads {}.",
                name(viewing),
                name(active)
            ),
            None => format!(
                "{} is shown read-only: this project has no Hack config yet.",
                name(viewing)
            ),
        };
        let back = match &active {
            Some(active) => format!("Open {}", name(active)),
            None => "Back to Config".to_owned(),
        };
        Some(
            div()
                .pb(space::S4)
                .flex()
                .items_center()
                .gap(space::S4)
                .child(muted(note, ui))
                .child(
                    text_link("config-viewed-back", back, ui)
                        .on_click(cx.listener(|app, _, _, cx| app.close_viewed(cx))),
                )
                .into_any_element(),
        )
    }

    fn config_bar(&self, ui: &Ui, cx: &mut Context<Self>) -> AnyElement {
        let pane = &self.config;
        let path = pane.file.clone();
        // This file's own Git state, from the shared read; nothing until
        // that read is in.
        let meta = if pane.global {
            self.global_state_line()
        } else {
            match self.config_file_committed() {
                Some(true) => format!("{} · committed", pane.relative_path()),
                Some(false) => format!("{} · not committed", pane.relative_path()),
                None => pane.relative_path(),
            }
        };
        let (glyph, title) = if pane.global {
            (Glyph::Sliders, "Global config".to_owned())
        } else {
            (Glyph::FileText, pane.file_name())
        };
        let segment = |id: &'static str, label: &'static str, glyph: Glyph, mode: Mode, ui: &Ui| {
            let selected = pane.mode == mode;
            div()
                .id(id)
                .w(SEGMENT_W)
                .h(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .gap(space::S2)
                .cursor_pointer()
                .type_step(if selected {
                    text::BODY_STRONG
                } else {
                    text::BODY
                })
                .text_color(if selected {
                    ui.p.text_primary
                } else {
                    ui.p.text_secondary
                })
                .when(selected, |d| d.bg(ui.p.selection))
                .child(icon(glyph, px(14.), ui.p.text_secondary))
                .child(label)
        };
        div()
            .h(BAR_H)
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(space::S4)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .child(icon(glyph, px(14.), ui.p.text_secondary))
                    .child(
                        div()
                            .type_step(text::HEADLINE)
                            .text_color(ui.p.text_primary)
                            .child(title),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_step(text::SMALL)
                    .text_color(ui.p.text_muted)
                    .child(meta),
            )
            // Global config names its path on the line below instead.
            .when(!pane.global, |bar| {
                bar.child(
                    action_button("config-copy-path", Glyph::Copy, "Copy path", true, ui)
                        .w(PAIRED_W)
                        .justify_center()
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                path.display().to_string(),
                            ))
                        }),
                )
            })
            .child(
                self.editor_button(pane.file.clone(), ui, cx)
                    .w(PAIRED_W)
                    .justify_center(),
            )
            .child(
                div()
                    .flex()
                    .rounded(px(4.))
                    .overflow_hidden()
                    .hairline(ui.p.border_strong)
                    .child(
                        segment(
                            "config-mode-form",
                            "Form",
                            Glyph::ListFilter,
                            Mode::Form,
                            ui,
                        )
                        .on_click(cx.listener(|app, _, _, cx| {
                            app.config.mode = Mode::Form;
                            cx.notify();
                        })),
                    )
                    .child(
                        segment(
                            "config-mode-source",
                            "Source",
                            Glyph::Braces,
                            Mode::Source,
                            ui,
                        )
                        .on_click(cx.listener(|app, _, _, cx| {
                            let line = app.config_section_line();
                            app.open_config_source_at(line, cx);
                        })),
                    ),
            )
            .into_any_element()
    }

    fn config_section_line(&self) -> Option<usize> {
        let buffer = self.config.buffer()?;
        let root = buffer.tree()?.ok()?;
        sections::start_lines(buffer.draft(), &root)
            .into_iter()
            .find(|(section, _)| *section == self.config.section)
            .map(|(_, line)| line)
    }

    /// Form: the selected section, read from the draft. Values the form
    /// can't edit yet show with "Edit in Source", which always can.
    fn config_form(&mut self, ui: &Ui, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // The editors work on a draft that parses; otherwise the states below.
        if let Some(Ok(root)) = self
            .config
            .buffer()
            .filter(|buffer| buffer.format() == Format::Json)
            .and_then(Buffer::tree)
        {
            // Global config is one form: its options.
            if self.config.global {
                return self.config_settings(ui, window, cx);
            }
            match self.config.section {
                Section::Lifecycle => return self.config_lifecycle(ui, window, cx),
                Section::Settings => return self.config_settings(ui, window, cx),
                Section::Services => {
                    let kind = DocKind::detect(&root);
                    return self.config_services(kind, ui, window, cx);
                }
                Section::Overview => {
                    let kind = DocKind::detect(&root);
                    return self.config_overview(&root, kind, ui, cx);
                }
                _ => {}
            }
        }
        let pane = &self.config;
        let Some(buffer) = pane.buffer() else {
            return div().into_any_element();
        };
        if pane.section == Section::NotCommitted {
            return div()
                .id("config-not-committed")
                .flex_1()
                .overflow_y_scroll()
                .child(self.config_changes(ui, cx))
                .into_any_element();
        }
        if buffer.format() == Format::Text {
            return state_block(
                "hack.toml",
                format!(
                    "{} is shown in Source",
                    buffer
                        .path()
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(TOML_FILE)
                ),
                ui,
            )
            .child(muted(
                "The form reads hack.config.json. Edit this file in Source.",
                ui,
            ))
            .child(self.source_link("config-open-source-text", None, ui, cx))
            .into_any_element();
        }
        let root = match buffer.tree() {
            Some(Ok(root)) => root,
            Some(Err(error)) if !buffer.is_dirty() => {
                // The file on disk doesn't parse: the Can't read state.
                return state_block(
                    "Can't read",
                    format!("{} has a syntax error", pane.file_name()),
                    ui,
                )
                .child(error_line(error.to_string(), ui))
                .child(muted("Running copies keep the last good config.", ui))
                .child(
                    div()
                        .flex()
                        .gap(space::S4)
                        .child(self.source_link(
                            "config-cant-read-source",
                            Some(error.line),
                            ui,
                            cx,
                        ))
                        .child(
                            self.editor_button(pane.file.clone(), ui, cx)
                                .w(PAIRED_W)
                                .justify_center(),
                        ),
                )
                .into_any_element();
            }
            Some(Err(error)) => {
                // Mid-edit in Source: Form waits, nothing is lost.
                return div()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .py(space::S4)
                    .child(muted(
                        format!(
                            "Source has a syntax error on line {}. Fix it to use Form.",
                            error.line
                        ),
                        ui,
                    ))
                    .child(
                        text_link("config-form-show-source", "Show in Source", ui).on_click(
                            cx.listener(move |app, _, _, cx| {
                                app.open_config_source_at(Some(error.line), cx)
                            }),
                        ),
                    )
                    .into_any_element();
            }
            None => return div().into_any_element(),
        };
        let kind = DocKind::detect(&root);
        let section = pane.section;
        // One line index per render: many keys never mean a rescan each.
        let lines = json::Lines::new(buffer.draft());
        let members: Vec<(String, String, usize)> = if section == Section::Overview {
            Section::EDITABLE[1..]
                .iter()
                .map(|section| {
                    let keys = sections::keys(&root, *section);
                    let line = keys.first().map(|member| lines.line(member.key_span.start));
                    let summary = if keys.is_empty() {
                        if *section == Section::Services && kind == DocKind::Legacy {
                            "in docker-compose.yml".to_owned()
                        } else {
                            "nothing set".to_owned()
                        }
                    } else {
                        let mut names = keys
                            .iter()
                            .take(SUMMARY_KEYS)
                            .map(|member| member.key.as_str())
                            .collect::<Vec<_>>()
                            .join(", ");
                        if keys.len() > SUMMARY_KEYS {
                            names.push_str(&format!(" and {} more", keys.len() - SUMMARY_KEYS));
                        }
                        names
                    };
                    (section.title().to_owned(), summary, line.unwrap_or(1))
                })
                .collect()
        } else {
            // A file can hold far more keys than a form can show; past
            // FORM_ROWS one row points to the rest in Source.
            let keys = sections::keys(&root, section);
            let mut rows: Vec<(String, String, usize)> = keys
                .iter()
                .take(FORM_ROWS)
                .map(|member| {
                    (
                        member.key.clone(),
                        value_summary(&member.value),
                        lines.line(member.key_span.start),
                    )
                })
                .collect();
            if let Some(next) = keys.get(FORM_ROWS) {
                rows.push((
                    format!("{} more keys", keys.len() - FORM_ROWS),
                    "not listed here".to_owned(),
                    lines.line(next.key_span.start),
                ));
            }
            rows
        };
        // Each top-level key's first error, found once per render.
        let mut problems: HashMap<String, Issue> = HashMap::new();
        if section != Section::Overview {
            for issue in pane.all_issues() {
                if issue.severity != Severity::Error {
                    continue;
                }
                if let Some(json::Segment::Key(key)) =
                    issue.path.as_ref().and_then(|path| path.0.first())
                {
                    problems.entry(key.clone()).or_insert(issue);
                }
            }
        }
        let mut rows = div().flex().flex_col();
        if members.is_empty() {
            rows = rows.child(
                div()
                    .py(space::S4)
                    .child(muted(empty_section_note(section, kind), ui)),
            );
        }
        for (index, (label, summary, line)) in members.into_iter().enumerate() {
            let problem = problems.get(&label).cloned();
            let jump = problem
                .as_ref()
                .and_then(|issue| issue.line)
                .unwrap_or(line);
            rows = rows.child(
                div()
                    .min_h(px(36.))
                    .py(space::S4)
                    .flex()
                    .flex_col()
                    .gap(space::S2)
                    .hairline_b(ui.p.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S6)
                            .child(
                                div()
                                    .w(px(200.))
                                    .flex_shrink_0()
                                    .type_step(text::BODY_STRONG)
                                    .text_color(ui.p.text_primary)
                                    .child(label),
                            )
                            .child(
                                mono(summary, ui)
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(ui.p.text_secondary),
                            )
                            .child(
                                text_link(("config-form-source", index), "Edit in Source", ui)
                                    .on_click(cx.listener(move |app, _, _, cx| {
                                        app.open_config_source_at(Some(jump), cx)
                                    })),
                            ),
                    )
                    .children(problem.map(|issue| error_line(issue.message, ui))),
            );
        }
        div()
            .id("config-form")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                div()
                    .pb(space::S4)
                    .child(
                        div()
                            .type_step(text::HEADLINE)
                            .text_color(ui.p.text_primary)
                            .child(section.title()),
                    )
                    .child(muted(section_note(section, kind), ui)),
            )
            .child(rows)
            .into_any_element()
    }

    fn config_changes(&self, ui: &Ui, cx: &mut Context<Self>) -> AnyElement {
        let reading = self.changes_reading();
        let changes = self.changes_for(&self.config.selection.root);
        let summary = match changes {
            None => "Reading Git status…".to_owned(),
            Some(Err(error)) => (*error).to_owned(),
            Some(Ok(changes)) if changes.files.is_empty() => {
                "No Hack files changed since the last commit.".to_owned()
            }
            Some(Ok(changes)) => format!(
                "{} Hack file{} changed since the last commit. Review before you push.",
                changes.files.len(),
                if changes.files.len() == 1 { "" } else { "s" }
            ),
        };
        let files = changes
            .and_then(|changes| changes.as_ref().ok())
            .map(|changes| changes.files.as_slice())
            .unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap(space::S4)
            .child(
                div()
                    .type_step(text::HEADLINE)
                    .text_color(ui.p.text_primary)
                    .child(Section::NotCommitted.title()),
            )
            .child(muted(summary, ui))
            .children(files.iter().map(|file| {
                div()
                    .py(space::S4)
                    .flex()
                    .items_center()
                    .gap(space::S6)
                    .hairline_b(ui.p.border)
                    .child(mono(file.path.clone(), ui).flex_1().min_w_0().truncate())
                    .child(muted(file.state.clone(), ui))
            }))
            .child(
                div().pt(space::S4).child(
                    action_button(
                        "config-check-git",
                        Glyph::Restart,
                        "Check again",
                        !reading,
                        ui,
                    )
                    .w(PAIRED_W)
                    .justify_center()
                    .when(!reading, |button| {
                        button.on_click(cx.listener(|app, _, _, cx| app.read_changes(cx)))
                    }),
                ),
            )
            .into_any_element()
    }

    fn source_link(
        &self,
        id: &'static str,
        line: Option<usize>,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        action_button(id, Glyph::Braces, "Open Source", true, ui)
            .w(PAIRED_W)
            .justify_center()
            .on_click(cx.listener(move |app, _, _, cx| app.open_config_source_at(line, cx)))
    }

    fn config_source(
        &mut self,
        ui: &Ui,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(buffer) = self.config.buffer() else {
            return div().into_any_element();
        };
        let draft = buffer.draft().to_owned();
        let read_only =
            buffer.read_only() || matches!(buffer.phase(), Phase::ChangedOutside | Phase::Deleted);
        let file = buffer.path().to_owned();
        let language = match file.extension().and_then(|ext| ext.to_str()) {
            Some("json") => "json",
            Some("yml" | "yaml") => "yaml",
            _ => "toml",
        };
        let reuse = self
            .config
            .editor
            .as_ref()
            .is_some_and(|editor| editor.file == file);
        let editor = if reuse {
            let editor = self.config.editor.as_mut().expect("checked above");
            if editor.text != draft {
                // Form, undo, revert or a reload changed the draft.
                editor.text.clone_from(&draft);
                let state = editor.state.clone();
                state.update(cx, |state, cx| state.set_value(draft.clone(), window, cx));
            }
            editor.state.clone()
        } else {
            let state = cx.new(|cx| {
                let mut state = EditorState::new(window, cx).language(language);
                state.set_value(draft.clone(), window, cx);
                state
            });
            let subscription = cx.subscribe(&state, |app, state, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = state.read(cx).value().to_string();
                    app.queue_source_text(text, cx);
                }
            });
            self.config.editor = Some(SourceEditor {
                file,
                state: state.clone(),
                text: draft.clone(),
                _subscription: subscription,
            });
            state
        };
        let diagnostics: Vec<_> = self
            .config
            .all_issues()
            .into_iter()
            .filter_map(|issue| {
                let line = u32::try_from(issue.line?.saturating_sub(1)).ok()?;
                Some(
                    gpui_kit::base::input::Diagnostic::new(
                        Position::new(line, 0)..Position::new(line.saturating_add(1), 0),
                        issue.message,
                    )
                    .with_severity(match issue.severity {
                        Severity::Error => gpui_kit::base::input::DiagnosticSeverity::Error,
                        Severity::Warning => gpui_kit::base::input::DiagnosticSeverity::Warning,
                    }),
                )
            })
            .collect();
        editor.update(cx, |state, _| {
            if let Some(list) = state.diagnostics_mut() {
                list.clear();
                list.extend(diagnostics);
            }
        });
        if let Some(line) = self.config.pending_line.take() {
            let line = u32::try_from(line.saturating_sub(1)).unwrap_or(u32::MAX);
            editor.update(cx, |state, cx| {
                state.set_cursor_position(Position::new(line, 0), window, cx);
                state.focus(window, cx);
            });
        }
        let first = self
            .config
            .all_issues()
            .into_iter()
            .find(|issue| issue.severity == Severity::Error && issue.line.is_some());
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(space::S4)
            .children(first.map(|issue| {
                let line = issue.line.unwrap_or(1);
                let message = if issue.message.starts_with("Line ") {
                    issue.message
                } else {
                    format!("Line {line}: {}", issue.message)
                };
                div()
                    .flex()
                    .items_center()
                    .gap(space::S4)
                    .child(error_line(message, ui))
                    .child(text_link("config-source-show-line", "Show", ui).on_click(
                        cx.listener(move |app, _, _, cx| app.open_config_source_at(Some(line), cx)),
                    ))
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .rounded(px(4.))
                    .overflow_hidden()
                    .bg(ui.p.surface_1)
                    .child(
                        Editor::new(&editor)
                            .readonly(read_only)
                            .appearance(false)
                            .bordered(false)
                            .h(relative(1.))
                            .aria_label(self.config.file_name()),
                    ),
            )
            .into_any_element()
    }

    /// Source keystrokes reach the draft at once, so the draft is dirty (and
    /// never quietly reloaded) from the first keystroke. Only the slower
    /// checks wait for typing to pause.
    fn queue_source_text(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(editor) = self.config.editor.as_mut() else {
            return;
        };
        if editor.text == text {
            return;
        }
        editor.text.clone_from(&text);
        let Some(buffer) = self.config.buffer_mut() else {
            return;
        };
        buffer.set_text(&text);
        self.config.saved_at = None;
        self.config.copied_edits = false;
        self.config.error = None;
        self.config.source_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SOURCE_DEBOUNCE).await;
            let _ = this.update(cx, |app, cx| {
                app.config.source_task = None;
                app.config.refresh_issues();
                app.queue_config_check(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The bottom dock: unsaved changes, problems, outside changes and the
    /// save result. Paired buttons are the same size.
    fn config_dock(&self, ui: &Ui, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pane = &self.config;
        let buffer = pane.buffer()?;
        if buffer.read_only() {
            return None;
        }
        let name = pane.file_name();
        let dock = || {
            div()
                .h(DOCK_H)
                .flex_shrink_0()
                .px(space::S7)
                .flex()
                .items_center()
                .gap(space::S6)
                .hairline_t(ui.p.border)
        };
        match buffer.phase() {
            Phase::ChangedOutside => {
                let merge = buffer.merge_check();
                let merge_note = match &merge {
                    Ok(_) => {
                        "It touched other keys than your edits, so Merge can keep both.".to_owned()
                    }
                    Err(MergeBlock::Conflicts(path)) => {
                        format!("Both changed {path}, so Merge is off.")
                    }
                    Err(MergeBlock::SourceEdits) => {
                        "You edited in Source, so Merge is off.".to_owned()
                    }
                    Err(MergeBlock::TheirsInvalid) => {
                        "The file on disk doesn't parse or isn't text, so Merge is off.".to_owned()
                    }
                    Err(MergeBlock::NoConflict) => String::new(),
                };
                return Some(
                    dock()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    strong(
                                        format!(
                                            "{name} changed on disk. Nothing was saved. Pick one."
                                        ),
                                        ui,
                                    )
                                    .truncate(),
                                )
                                .child(muted(merge_note, ui).truncate()),
                        )
                        .child(
                            action_button(
                                "config-reload",
                                Glyph::Restart,
                                "Reload",
                                buffer.outside().is_some_and(|outside| outside.text),
                                ui,
                            )
                            .w(DOCK_BUTTON_W)
                            .justify_center()
                            .when(
                                buffer.outside().is_some_and(|outside| outside.text),
                                |button| {
                                    button.on_click(cx.listener(|app, _, _, cx| {
                                        let Some(buffer) = app.config.buffer_mut() else {
                                            return;
                                        };
                                        let patch = buffer.reload();
                                        if let Some(patch) = patch {
                                            cx.write_to_clipboard(ClipboardItem::new_string(patch));
                                            app.config.copied_edits = true;
                                        }
                                        app.config.reloaded_at = Some(SystemTime::now());
                                        app.config.saved_at = None;
                                        app.config.refresh_issues();
                                        app.queue_config_check(cx);
                                        cx.notify();
                                    }))
                                },
                            ),
                        )
                        .child(
                            action_button("config-keep-mine", Glyph::Pencil, "Keep mine", true, ui)
                                .w(DOCK_BUTTON_W)
                                .justify_center()
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.edit_config(cx, |buffer| {
                                        buffer.keep_mine();
                                    });
                                })),
                        )
                        .child(
                            action_button(
                                "config-merge",
                                Glyph::Layers,
                                "Merge",
                                merge.is_ok(),
                                ui,
                            )
                            .w(DOCK_BUTTON_W)
                            .justify_center()
                            .when(merge.is_ok(), |button| {
                                button.on_click(cx.listener(|app, _, _, cx| {
                                    app.edit_config(cx, |buffer| {
                                        let _ = buffer.merge();
                                    });
                                }))
                            }),
                        )
                        .into_any_element(),
                );
            }
            Phase::Deleted => {
                return Some(
                    dock()
                        .child(strong(format!("{name} isn't there any more."), ui).flex_1())
                        .child(
                            action_button("config-recreate", Glyph::Plus, "Recreate", true, ui)
                                .w(PAIRED_W)
                                .justify_center()
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.edit_config(cx, |buffer| {
                                        buffer.recreate();
                                    });
                                })),
                        )
                        .child(
                            action_button("config-close", Glyph::Close, "Close", true, ui)
                                .w(PAIRED_W)
                                .justify_center()
                                .on_click(cx.listener(|app, _, _, cx| {
                                    let file = app.config.file.clone();
                                    app.config.buffers.remove(&file);
                                    app.config.editor = None;
                                    app.config.load = Load::Missing;
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                );
            }
            Phase::Clean | Phase::Dirty => {}
        }
        let issues = pane.all_issues();
        let errors = issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .count();
        let first_line = issues
            .iter()
            .find(|issue| issue.severity == Severity::Error)
            .and_then(|issue| issue.line);
        let dirty = buffer.is_dirty();
        let problem = (errors > 0).then(|| {
            let label = match (pane.mode, first_line) {
                (Mode::Source, Some(line)) if errors == 1 => format!("Line {line} needs a fix"),
                _ if errors == 1 => "1 problem needs a fix".to_owned(),
                _ => format!("{errors} problems need a fix"),
            };
            div()
                .flex()
                .items_center()
                .gap(space::S4)
                .child(error_line(label, ui))
                .child(
                    text_link("config-show-issue", "Show", ui)
                        .on_click(cx.listener(|app, _, _, cx| app.show_config_issue(cx))),
                )
        });
        let check = match &pane.cli {
            CliState::Idle => None,
            CliState::Checking => Some("Checking…".to_owned()),
            CliState::Checked { at, result, .. } => Some(match result {
                CliCheck::Valid => format!("Valid · checked {}", short_time(*at)),
                CliCheck::Problems(_) => format!("Checked {}", short_time(*at)),
                CliCheck::Unavailable(message) => message.clone(),
            }),
        };
        if dirty {
            let changed = buffer.changed_lines();
            let lead = if buffer.overwrite_armed() {
                format!("Saving replaces the changes on disk in {name}.")
            } else {
                format!(
                    "{changed} unsaved {} in {name}",
                    if changed == 1 { "change" } else { "changes" }
                )
            };
            let can_save = pane.can_save();
            let save = if can_save {
                primary_button("config-save", Glyph::Check, "Save", ui)
                    .on_click(cx.listener(|app, _, _, cx| app.save_config(cx)))
            } else {
                action_button("config-save", Glyph::Check, "Save", false, ui)
            };
            return Some(
                dock()
                    .child(strong(lead, ui).flex_shrink_0())
                    .children(problem)
                    .children(pane.error.clone().map(|error| error_line(error, ui)))
                    .children(check.filter(|_| errors == 0).map(|check| muted(check, ui)))
                    .child(div().flex_1())
                    .when(buffer.moved(), |dock| {
                        dock.child(
                            action_button("config-reopen", Glyph::FileText, "Reopen", true, ui)
                                .w(DOCK_BUTTON_W)
                                .justify_center()
                                .on_click(cx.listener(|app, _, _, cx| app.reopen_moved_config(cx))),
                        )
                    })
                    .child(
                        action_button("config-revert", Glyph::Restart, "Revert", true, ui)
                            .w(DOCK_BUTTON_W)
                            .justify_center()
                            .on_click(cx.listener(|app, _, _, cx| {
                                app.edit_config(cx, Buffer::revert);
                            })),
                    )
                    .child(save.w(DOCK_BUTTON_W).justify_center())
                    .into_any_element(),
            );
        }
        if let Some(at) = pane.saved_at {
            let saved = match (&pane.cli, problem.is_some()) {
                (_, true) => format!(
                    "Saved {}. {errors} problem{} found",
                    short_time(at),
                    if errors == 1 { "" } else { "s" }
                ),
                _ => format!("Saved {}", short_time(at)),
            };
            return Some(
                dock()
                    .child(icon(Glyph::Check, px(14.), ui.p.text_primary))
                    .child(strong(saved, ui))
                    .children(problem)
                    .children(check.filter(|_| errors == 0).map(|check| muted(check, ui)))
                    .children(pane.error.clone().map(|error| error_line(error, ui)))
                    .child(div().flex_1())
                    .when(buffer.can_restore_previous(), |d| {
                        d.child(
                            text_link("config-restore-previous", "Restore previous version", ui)
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.edit_config(cx, |buffer| {
                                        buffer.restore_previous();
                                    });
                                })),
                        )
                    })
                    // A project restarts to pick up its config; the CLI reads
                    // the global file on its next command.
                    .when(!pane.global, |d| {
                        d.child(
                            action_button(
                                "config-restart",
                                Glyph::Restart,
                                if pane.restarting {
                                    "Restarting…"
                                } else {
                                    "Restart"
                                },
                                !pane.restarting,
                                ui,
                            )
                            .w(DOCK_BUTTON_W)
                            .justify_center()
                            .on_click(cx.listener(|app, _, _, cx| app.restart_config(cx))),
                        )
                        .child(
                            action_button("config-later", Glyph::Clock, "Later", true, ui)
                                .w(DOCK_BUTTON_W)
                                .justify_center()
                                .on_click(cx.listener(|app, _, _, cx| {
                                    app.config.saved_at = None;
                                    cx.notify();
                                })),
                        )
                    })
                    .into_any_element(),
            );
        }
        // A file that doesn't parse on disk shows the Can't read state
        // instead of a dock.
        if buffer.syntax_error().is_some() && pane.error.is_none() {
            return None;
        }
        if problem.is_some() || pane.error.is_some() {
            return Some(
                dock()
                    .children(problem)
                    .children(pane.error.clone().map(|error| error_line(error, ui)))
                    .into_any_element(),
            );
        }
        let quiet = pane
            .reloaded_at
            .map(|at| {
                if pane.copied_edits {
                    format!(
                        "Reloaded {} · your edits were copied as a patch",
                        short_time(at)
                    )
                } else {
                    format!("Reloaded {}", short_time(at))
                }
            })
            .or(check)?;
        Some(dock().child(muted(quiet, ui)).into_any_element())
    }

    #[cfg(hack_terminal)]
    fn run_config_init(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use hack_desktop_core::terminal::{
            CommandAvailability, CommandControl, CommandControlSize, CommandExit,
        };
        let selection = self.config.selection.clone();
        let source = self.source.pinned().unwrap_or_else(|| self.source.clone());
        let spec = match source.config_init_command() {
            Ok(spec) => spec,
            Err(message) => {
                self.config.error = Some(message);
                cx.notify();
                return;
            }
        };
        self.config.error = None;
        self.run_init_in_drawer(
            CommandControl {
                id: format!("config-init:{}", selection.root.display()),
                label: "hack init".into(),
                title: "Terminal".into(),
                availability: CommandAvailability::Ready(spec),
                size: CommandControlSize::Standard,
                cwd: Some(selection.root.clone()),
                expects_password: false,
            },
            move |app, completion, cx| {
                if completion.exit != CommandExit::Code(0) {
                    return;
                }
                let found = candidates(&selection.root)
                    .iter()
                    .any(|(file, _)| file.exists());
                app.command_checked(
                    completion.run,
                    if found {
                        Ok(())
                    } else {
                        Err("The checkout still has no Hack config.".into())
                    },
                    cx,
                );
                app.refresh_now_async(cx);
                if app.config.selection == selection && app.tab == TAB {
                    app.open_config(cx);
                    app.load_config_copies(cx);
                }
            },
            window,
            cx,
        );
    }

    fn config_missing(&self, ui: &Ui, cx: &mut Context<Self>) -> AnyElement {
        let can_run = cfg!(hack_terminal)
            && !self.config.selection.root.as_os_str().is_empty()
            && !self.machine.busy();
        let run = if can_run {
            primary_button("config-init", Glyph::Play, "Run", ui)
        } else {
            action_button("config-init", Glyph::Play, "Run", false, ui)
        };
        state_block("No config yet", "This folder has no Hack config", ui)
            .child(muted(
                "Set it up once. Every worktree of this repo shares it.",
                ui,
            ))
            .child(
                div()
                    .h(px(36.))
                    .px(space::S6)
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .hairline(ui.p.border_strong)
                    .child(mono("hack init", ui)),
            )
            .child(
                div()
                    .flex()
                    .gap(space::S4)
                    .child(run.w(PAIRED_W).justify_center().on_click(cx.listener(
                        |_app, _, _window, _cx| {
                            #[cfg(hack_terminal)]
                            _app.run_config_init(_window, _cx);
                        },
                    )))
                    .child(
                        action_button("config-init-copy", Glyph::Copy, "Copy", true, ui)
                            .w(PAIRED_W)
                            .justify_center()
                            .on_click(|_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string("hack init".into()))
                            }),
                    ),
            )
            .child(muted("Run opens the terminal drawer.", ui))
            .children(
                self.config
                    .error
                    .as_ref()
                    .map(|error| error_line(error.clone(), ui)),
            )
            .into_any_element()
    }

    fn editor_button(
        &self,
        file: PathBuf,
        ui: &Ui,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<gpui_kit::Div> {
        action_button(
            "config-open-editor",
            Glyph::ExternalLink,
            "Open in editor",
            true,
            ui,
        )
        .on_click(cx.listener(move |app, _, _, cx| {
            if !app.live {
                return;
            }
            let path = file.clone();
            cx.background_executor()
                .spawn(async move {
                    if !path.is_absolute() {
                        return;
                    }
                    #[cfg(target_os = "macos")]
                    let _ = std::process::Command::new("/usr/bin/open")
                        .arg("-t")
                        .arg(path)
                        .status();
                    #[cfg(not(target_os = "macos"))]
                    let _ = std::process::Command::new("xdg-open").arg(path).status();
                })
                .detach();
        }))
    }
}

fn section_note(section: Section, kind: DocKind) -> &'static str {
    match (section, kind) {
        (Section::Overview, _) => "What this file sets, by section.",
        (Section::Services, DocKind::Native) => "Services, jobs and routes in this file.",
        (Section::Services, DocKind::Legacy) => {
            "This project keeps services and routes in docker-compose.yml."
        }
        (Section::Lifecycle, _) => "What runs before, during and after hack up and hack down.",
        (Section::Settings, _) => "Options this project sets.",
        (Section::Requirements, _) => "Tools and logins this project needs.",
        (Section::NotCommitted, _) => "Hack files changed since the last commit.",
    }
}

fn empty_section_note(section: Section, kind: DocKind) -> &'static str {
    match (section, kind) {
        (Section::Services, DocKind::Legacy) => {
            "Nothing here. Services and routes are in docker-compose.yml."
        }
        _ => "This file doesn't set anything here yet.",
    }
}

/// A short, copyable rendering of a value for a form row.
fn value_summary(node: &Node) -> String {
    match &node.kind {
        json::Kind::Object(members) => {
            if members.is_empty() {
                return "{}".into();
            }
            let mut keys = members
                .iter()
                .take(SUMMARY_KEYS)
                .map(|member| member.key.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            if members.len() > SUMMARY_KEYS {
                keys.push_str(&format!(" and {} more", members.len() - SUMMARY_KEYS));
            }
            clipped(keys)
        }
        json::Kind::Array(items) => format!(
            "{} item{}",
            items.len(),
            if items.len() == 1 { "" } else { "s" }
        ),
        _ => clipped(node.to_value().to_string()),
    }
}

/// At most [`SUMMARY_CHARS`] characters, with an ellipsis when cut.
fn clipped(text: String) -> String {
    match text.char_indices().nth(SUMMARY_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

fn state_block(
    label: impl Into<SharedString>,
    title: impl Into<SharedString>,
    ui: &Ui,
) -> gpui_kit::Div {
    div()
        .max_w(px(480.))
        .px(space::S7)
        .py(space::S7)
        .flex()
        .flex_col()
        .gap(space::S6)
        .child(
            div()
                .type_step(text::MICRO)
                .text_color(ui.p.text_muted)
                .child(label.into().to_uppercase()),
        )
        .child(
            div()
                .type_step(text::HEADLINE)
                .text_color(ui.p.text_primary)
                .child(title.into()),
        )
}

fn config_loading(instance: &str, ui: &Ui) -> AnyElement {
    div()
        .px(space::S7)
        .py(space::S7)
        .flex()
        .flex_col()
        .gap(space::S7)
        .child(muted(format!("Reading config for {instance}…"), ui))
        .children((0..5).map(|row| {
            div()
                .flex()
                .gap(space::S6)
                .child(skeleton(120. + (row % 2) as f32 * 24., ui))
                .child(skeleton(200., ui))
        }))
        .into_any_element()
}

/// The draft line a dotted settings key starts on, for Edit in Source.
fn key_line(pane: &ConfigPane, key: &str) -> Option<usize> {
    let buffer = pane.buffer()?;
    let root = buffer.tree()?.ok()?;
    let node = root.get(&JsonPath::parse(&format!("/{}", key.replace('.', "/"))))?;
    Some(json::line_col(buffer.draft(), node.span.start).0)
}

fn muted(label: impl Into<SharedString>, ui: &Ui) -> gpui_kit::Div {
    div()
        .type_step(text::SMALL)
        .text_color(ui.p.text_muted)
        .child(label.into())
}

fn strong(label: impl Into<SharedString>, ui: &Ui) -> gpui_kit::Div {
    div()
        .type_step(text::BODY_STRONG)
        .text_color(ui.p.text_primary)
        .child(label.into())
}

fn mono(label: impl Into<SharedString>, ui: &Ui) -> gpui_kit::Div {
    div()
        .font_family(ui.mono.clone())
        .type_step(text::MONO)
        .child(label.into())
}

/// A calm inline error: the glyph and text in the error colour, no box.
fn error_line(label: impl Into<SharedString>, ui: &Ui) -> gpui_kit::Div {
    div()
        .flex()
        .items_center()
        .gap(space::S2)
        .type_step(text::SMALL)
        .text_color(ui.p.states.failed.fg)
        .child(icon(Glyph::CircleAlert, px(14.), ui.p.states.failed.fg))
        .child(label.into())
}

fn text_link(
    id: impl Into<gpui_kit::ElementId>,
    label: impl Into<SharedString>,
    ui: &Ui,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .type_step(text::SMALL_STRONG)
        .text_color(ui.p.text_primary)
        .underline()
        .cursor_pointer()
        .child(label.into())
}

/// Env › Declared by writes declarations through Config's draft, like any
/// Form edit: the ops patch the text, nothing is saved, and Config's dock
/// then shows the change for review and Save.
impl HackApp {
    /// The project pane, shown or parked.
    fn project_config(&mut self) -> &mut ConfigPane {
        if self.config.global {
            &mut self.parked_config
        } else {
            &mut self.config
        }
    }

    /// The project's draft of `file` if Config holds one, and whether it
    /// has unsaved edits.
    pub(crate) fn config_draft_text(&self, file: &Path) -> Option<(String, bool)> {
        let pane = if self.config.global {
            &self.parked_config
        } else {
            &self.config
        };
        pane.buffers
            .get(file)
            .map(|buffer| (buffer.draft().to_owned(), buffer.is_dirty()))
    }

    /// Patch the project's draft of `file`, opening the file first if Config
    /// hasn't. `make` derives the ops from the draft text as it is now, so
    /// they never rest on an older read. Nothing is written to disk; the
    /// draft's CLI check is asked again. `Err` is a calm sentence; the
    /// draft is then unchanged.
    pub(crate) fn patch_config_draft(
        &mut self,
        file: &Path,
        make: impl FnOnce(&str) -> Result<Vec<Op>, String>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let shown = !self.config.global;
        let pane = self.project_config();
        if !pane.buffers.contains_key(file) {
            let buffer = Buffer::open(file, Format::Json)
                .map_err(|_| "Hack couldn't read hack.config.json. Nothing changed.".to_owned())?;
            pane.buffers.insert(file.to_path_buf(), buffer);
        }
        let Some(buffer) = pane.buffers.get_mut(file) else {
            return Err("Hack couldn't read hack.config.json. Nothing changed.".into());
        };
        // A clean draft may be older than the file (Config stops watching
        // off its tab): take the disk's version first. A dirty one keeps the
        // user's edits and Config's outside-change handling.
        if !buffer.is_dirty() {
            let _ = buffer.check_disk();
        }
        if buffer.read_only() || buffer.untrusted().is_some() {
            return Err(
                "Hack can't change hack.config.json in this checkout. Nothing changed.".into(),
            );
        }
        if buffer.syntax_error().is_some() {
            return Err("hack.config.json has a syntax error. Fix it in Config first.".into());
        }
        let ops = make(buffer.draft())?;
        if ops.is_empty() {
            return Ok(());
        }
        buffer.edit_all(ops).map_err(|_| {
            "Hack couldn't change hack.config.json this way. Nothing changed.".to_owned()
        })?;
        let sync_open = pane.file == file;
        if sync_open {
            pane.refresh_issues();
            if shown {
                // The edit reset the CLI answer; ask again, or Save would
                // stay off until another edit.
                self.queue_config_check(cx);
            } else {
                // Parked behind Global config: the check runs on return.
                pane.recheck = Some(false);
            }
        }
        // Record the project/checkout owner when Config hasn't opened this
        // file yet (keep any existing Config owner intact), so Quit › Save all
        // can show and save a draft created from Env › Declared by.
        if !self.draft_owners.contains_key(file)
            && let Some((root, native)) = self.selected_root()
            && hack_desktop_core::env_usage::config_file(&root) == file
        {
            let key = self.model.selected_key();
            let cli = self
                .source
                .cli_choice()
                .and_then(|choice| choice.selected.map(|install| install.path));
            let branch = key.as_ref().and_then(|k| k.branch.clone());
            self.draft_owners.insert(
                file.to_path_buf(),
                DraftOwner::Project {
                    key,
                    selection: Selection {
                        cli,
                        root,
                        branch,
                        native,
                    },
                },
            );
        }
        Ok(())
    }
}

/// Other views' tests reach the pane's drafts through these.
#[cfg(all(test, feature = "screenshots"))]
impl ConfigPane {
    pub(crate) fn insert_draft(&mut self, buffer: Buffer) {
        self.buffers.insert(buffer.path().to_path_buf(), buffer);
    }

    pub(crate) fn drafts(&self) -> &HashMap<PathBuf, Buffer> {
        &self.buffers
    }

    /// Show `file` as the open config, as opening it would.
    pub(crate) fn show_file(&mut self, file: &Path) {
        self.file = file.to_path_buf();
        self.load = Load::Ready;
        self.refresh_issues();
    }

    /// Config shows this checkout.
    pub(crate) fn set_root_for_test(&mut self, root: &Path) {
        self.selection.root = root.to_path_buf();
    }

    /// A file opened read-only from Files is on screen.
    pub(crate) fn set_viewing_for_test(&mut self, file: &Path) {
        self.viewing = Some(file.to_path_buf());
        self.file = file.to_path_buf();
    }

    pub(crate) fn is_viewing(&self) -> bool {
        self.viewing.is_some()
    }

    /// A CLI check of the draft is queued or running.
    pub(crate) fn check_pending(&self) -> bool {
        self.check_task.is_some() || matches!(self.cli, CliState::Checking)
    }
}

#[cfg(test)]
mod tests {
    use hack_desktop_core::config_edit::{JsonPath, Op};
    use serde_json::json;

    use super::*;

    #[test]
    fn form_summaries_stay_short_for_huge_values() {
        let keys: Vec<String> = (0..1000).map(|i| format!("\"k{i}\": 1")).collect();
        let root = json::parse(&format!("{{{}}}", keys.join(","))).unwrap();
        let summary = value_summary(&root);
        assert!(summary.starts_with("k0, k1,"), "{summary}");
        assert!(summary.ends_with("and 992 more"), "{summary}");
        let long = json::parse(&format!("\"{}\"", "x".repeat(10_000))).unwrap();
        assert_eq!(value_summary(&long).chars().count(), SUMMARY_CHARS + 1);
    }

    fn pane_with(text: &str) -> ConfigPane {
        let path = PathBuf::from("/work/acme-web/.hack/hack.config.json");
        let mut pane = ConfigPane {
            file: path.clone(),
            load: Load::Ready,
            ..ConfigPane::default()
        };
        pane.buffers
            .insert(path.clone(), Buffer::from_text(&path, Format::Json, text));
        pane.refresh_issues();
        pane
    }

    #[test]
    fn save_stays_off_until_the_draft_is_dirty_and_valid() {
        let mut pane = pane_with("{\n  \"name\": \"acme-web\"\n}\n");
        assert!(!pane.can_save());
        pane.buffer_mut()
            .unwrap()
            .edit(Op::Set {
                path: JsonPath::parse("/lifecycle/up/before"),
                value: json!([{ "name": "migrate", "run": "" }]),
            })
            .unwrap();
        pane.refresh_issues();
        assert!(pane.blocks_save());
        assert!(!pane.can_save());
        assert!(pane.section_has_error(Section::Lifecycle));
        assert!(!pane.section_has_error(Section::Settings));
        pane.buffer_mut()
            .unwrap()
            .edit(Op::Set {
                path: JsonPath::parse("/lifecycle/up/before/0/run"),
                value: json!("bun run db:migrate"),
            })
            .unwrap();
        pane.refresh_issues();
        assert!(pane.can_save());
    }

    #[test]
    fn a_cli_problem_blocks_save_until_the_draft_changes() {
        let mut pane = pane_with("{\n  \"schema_version\": 1,\n  \"name\": \"acme-web\"\n}\n");
        pane.buffer_mut()
            .unwrap()
            .set_text("{\n  \"schema_version\": 1,\n  \"name\": \"acme\"\n}\n");
        pane.refresh_issues();
        pane.cli = CliState::Checked {
            at: SystemTime::now(),
            result: CliCheck::Problems(vec![Issue {
                layer: validate::Layer::Cli,
                severity: Severity::Error,
                path: Some(JsonPath::parse("/name")),
                line: Some(3),
                message: "Use a project name.".into(),
            }]),
        };
        assert!(!pane.can_save());
        assert!(pane.section_has_error(Section::Settings));
        pane.buffer_mut()
            .unwrap()
            .set_text("{\n  \"schema_version\": 1,\n  \"name\": \"acme-x\"\n}\n");
        pane.refresh_issues();
        assert!(matches!(pane.cli, CliState::Idle));
        // A native draft waits for the CLI's answer about this text.
        assert!(!pane.can_save());
        pane.cli = CliState::Checking;
        assert!(!pane.can_save());
        pane.cli = CliState::Checked {
            at: SystemTime::now(),
            result: CliCheck::Valid,
        };
        assert!(pane.can_save());
        // A CLI that can't run doesn't keep Save off forever.
        pane.cli = CliState::Checked {
            at: SystemTime::now(),
            result: CliCheck::Unavailable("no CLI".into()),
        };
        assert!(pane.can_save());
    }

    #[test]
    fn a_problem_found_after_save_stops_blocking_once_the_draft_changes() {
        let mut pane = pane_with("{\n  \"name\": \"acme-web\"\n}\n");
        pane.cli = CliState::Checked {
            at: SystemTime::now(),
            result: CliCheck::Problems(vec![Issue {
                layer: validate::Layer::Cli,
                severity: Severity::Error,
                path: None,
                line: None,
                message: "Expected valid Compose YAML.".into(),
            }]),
        };
        assert!(pane.blocks_save());
        pane.buffer_mut()
            .unwrap()
            .set_text("{\n  \"name\": \"acme-web-2\"\n}\n");
        pane.refresh_issues();
        assert!(!pane.blocks_save());
        assert!(pane.can_save());
    }

    #[test]
    fn discovery_uses_the_compose_folder_and_never_falls_back() {
        let root = std::env::temp_dir().join(format!(
            "hack-config-open-{}-{}",
            std::process::id(),
            next_read()
        ));
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        // A .dev project: its Compose file picks the folder.
        write(".dev/docker-compose.yml", "services: {}\n");
        write(".dev/hack.config.json", "{}\n");
        write(".dev/hack.project.json", "{}\n");
        let (file, opened) = open_file(&root);
        assert_eq!(file, root.join(".dev/hack.config.json"));
        assert!(opened.is_ok());
        // .hack with Compose wins, and a leftover .dev config is ignored.
        write(".hack/docker-compose.yml", "services: {}\n");
        let (file, opened) = open_file(&root);
        assert_eq!(file, root.join(".hack/hack.config.json"));
        assert!(matches!(opened, Err(OpenError::Missing)));
        write(".hack/hack.toml", "name = 'x'\n");
        assert_eq!(open_file(&root).0, root.join(".hack/hack.toml"));
        write(".hack/hack.project.json", "{}\n");
        assert_eq!(open_file(&root).0, root.join(".hack/hack.project.json"));
        let _ = std::fs::remove_dir_all(&root);
        let (file, opened) = open_file(&root);
        assert_eq!(file, root.join(".hack/hack.config.json"));
        assert!(matches!(opened, Err(OpenError::Missing)));
    }

    #[test]
    fn a_cached_draft_never_overrides_discovery() {
        let root = std::env::temp_dir().join(format!(
            "hack-config-cache-{}-{}",
            std::process::id(),
            next_read()
        ));
        std::fs::create_dir_all(root.join(".hack")).unwrap();
        let toml = root.join(".hack/hack.toml");
        let json = root.join(".hack/hack.config.json");
        std::fs::write(&toml, "name = 'x'\n").unwrap();
        let cached = |file: &Path| file == toml;
        assert_eq!(cached_file(&root, cached), Some(toml.clone()));
        // hack.config.json appears: it wins, so the TOML draft isn't reused.
        std::fs::write(&json, "{}\n").unwrap();
        assert_eq!(cached_file(&root, cached), None);
        // Nothing on disk: the draft stays reachable to show it was deleted.
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(cached_file(&root, cached), Some(toml));
    }

    #[test]
    fn a_clicked_hack_file_is_edited_only_if_hack_reads_it() {
        let root = std::env::temp_dir().join(format!(
            "hack-config-clicked-{}-{}",
            std::process::id(),
            next_read()
        ));
        std::fs::create_dir_all(root.join(".hack")).unwrap();
        std::fs::write(root.join(".hack/hack.config.json"), "{}\n").unwrap();
        std::fs::write(root.join(".hack/hack.toml"), "x\n").unwrap();
        std::fs::write(root.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
        // The config Hack reads opens as the draft.
        assert_eq!(viewed_instead(&root, ".hack/hack.config.json"), None);
        // Compose, and a config discovery passes over, are only viewed.
        for rel in [".hack/docker-compose.yml", ".hack/hack.toml"] {
            assert_eq!(viewed_instead(&root, rel), Some(root.join(rel)), "{rel}");
        }
        // Without hack.config.json, hack.toml is what Hack reads.
        std::fs::remove_file(root.join(".hack/hack.config.json")).unwrap();
        assert_eq!(viewed_instead(&root, ".hack/hack.toml"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_stops_when_another_config_now_comes_first() {
        let root = std::env::temp_dir().join(format!(
            "hack-config-precedence-{}-{}",
            std::process::id(),
            next_read()
        ));
        std::fs::create_dir_all(root.join(".hack")).unwrap();
        let toml = root.join(".hack/hack.toml");
        std::fs::write(&toml, "name = \"shop\"\n").unwrap();
        assert_eq!(save_blocked_by_discovery(&root, &toml), None);
        // A hack.config.json written meanwhile is what the CLI reads now.
        std::fs::write(root.join(".hack/hack.config.json"), "{}\n").unwrap();
        let why = save_blocked_by_discovery(&root, &toml).unwrap();
        assert!(
            why.starts_with(".hack/hack.config.json now comes first"),
            "{why}"
        );
        // A deleted hack.config.json can be recreated even with hack.toml
        // still there: written, it comes first again.
        let json = root.join(".hack/hack.config.json");
        std::fs::remove_file(&json).unwrap();
        assert_eq!(save_blocked_by_discovery(&root, &json), None);
        // A deleted file with nothing ahead of it can be recreated.
        std::fs::remove_file(&toml).unwrap();
        assert_eq!(save_blocked_by_discovery(&root, &toml), None);
        // The project folder moved: .dev's config isn't where the CLI looks.
        std::fs::create_dir_all(root.join(".dev")).unwrap();
        let dev = root.join(".dev/hack.config.json");
        std::fs::write(&dev, "{}\n").unwrap();
        std::fs::write(root.join(".dev/docker-compose.yml"), "services: {}\n").unwrap();
        assert_eq!(save_blocked_by_discovery(&root, &dev), None);
        std::fs::write(root.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
        let why = save_blocked_by_discovery(&root, &dev).unwrap();
        assert!(
            why.starts_with("Hack now looks for .hack/hack.config.json"),
            "{why}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_native_file_beside_any_legacy_input_is_a_conflict() {
        let root = std::env::temp_dir().join(format!(
            "hack-config-conflict-{}-{}",
            std::process::id(),
            next_read()
        ));
        for dir in [".hack", ".dev"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join(".hack/hack.project.json"), "{}\n").unwrap();
        assert_eq!(native_conflict(&root), None);
        for legacy in [
            ".hack/hack.config.json",
            ".hack/hack.toml",
            ".hack/docker-compose.yml",
            ".dev/docker-compose.yml",
            ".dev/hack.config.json",
            ".dev/hack.toml",
        ] {
            std::fs::write(root.join(legacy), "x\n").unwrap();
            let why = native_conflict(&root).unwrap();
            assert!(why.contains(legacy), "{why}");
            std::fs::remove_file(root.join(legacy)).unwrap();
        }
        // A native hack.config.json (schema_version) is a marker too.
        std::fs::remove_file(root.join(".hack/hack.project.json")).unwrap();
        std::fs::write(
            root.join(".hack/hack.config.json"),
            "{\"schema_version\": 1}\n",
        )
        .unwrap();
        assert_eq!(native_conflict(&root), None);
        std::fs::write(root.join(".dev/docker-compose.yml"), "services: {}\n").unwrap();
        assert!(
            native_conflict(&root)
                .unwrap()
                .contains(".hack/hack.config.json sits beside .dev/docker-compose.yml")
        );
        std::fs::remove_file(root.join(".dev/docker-compose.yml")).unwrap();
        // The probe reads like the editor: an oversized file isn't read
        // (the editor then refuses it), so it isn't taken as native.
        let big = format!(
            "{{\"schema_version\": 1, \"pad\": \"{}\"}}",
            "x".repeat(usize::try_from(disk::MAX_BYTES).unwrap())
        );
        std::fs::write(root.join(".hack/hack.config.json"), big).unwrap();
        assert!(!schema_versioned(&root.join(".hack/hack.config.json")));
        // Without schema_version it is the legacy file and no marker.
        std::fs::write(root.join(".hack/hack.config.json"), "{\"name\": \"x\"}\n").unwrap();
        std::fs::write(root.join(".hack/hack.toml"), "x\n").unwrap();
        assert_eq!(native_conflict(&root), None);
        std::fs::remove_file(root.join(".hack/hack.config.json")).unwrap();
        std::fs::remove_file(root.join(".hack/hack.toml")).unwrap();
        std::fs::write(root.join(".hack/hack.project.json"), "{}\n").unwrap();
        // A dangling link counts as present, for either side.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("nowhere"), root.join(".dev/hack.toml")).unwrap();
            assert!(native_conflict(&root).is_some());
            std::fs::remove_file(root.join(".dev/hack.toml")).unwrap();
            std::fs::remove_file(root.join(".hack/hack.project.json")).unwrap();
            std::os::unix::fs::symlink(root.join("nowhere"), root.join(".hack/hack.project.json"))
                .unwrap();
            std::fs::write(root.join(".hack/hack.config.json"), "{}\n").unwrap();
            assert!(native_conflict(&root).is_some());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_or_unreadable_config_is_looked_for_again() {
        let mut pane = ConfigPane {
            load: Load::Missing,
            ..ConfigPane::default()
        };
        assert!(pane.retry_open());
        pane.load = Load::Unreadable("x".into());
        assert!(pane.retry_open());
        pane.load = Load::Ready;
        assert!(!pane.retry_open());
    }

    #[test]
    fn drafts_survive_switching_the_cli() {
        let mut pane = pane_with("{}\n");
        pane.buffer_mut().unwrap().set_text("{\"name\": \"x\"}\n");
        pane.switch_cli(None);
        let kept = pane
            .buffers
            .get(Path::new("/work/acme-web/.hack/hack.config.json"))
            .unwrap();
        assert!(kept.is_dirty());
    }
}
