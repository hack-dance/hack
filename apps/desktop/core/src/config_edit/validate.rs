//! Validation layers, fastest first. Each issue sits on a path and a line so
//! the form can show it under its field and Source on its line.
//!
//! 1. Syntax: the parser (instant).
//! 2. Local checks the app can run on the text it holds: canonical step
//!    names, empty commands, port ranges, references to services that aren't
//!    in the file.
//! 3. The CLI, which only checks and never writes. A native draft is checked
//!    before save with `hack config validate --json --file`. A legacy project
//!    has no pre-save check yet, so it is checked right after save.
//!
//! Nothing here calls a file valid; only a clean CLI result does.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use serde::Deserialize;

use super::json::{self, JsonPath, Kind, Lines, Node};
use crate::runner::CliRunner;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    /// Shown, but doesn't turn Save off (an unknown key in a legacy file).
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Syntax,
    Local,
    Cli,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    pub layer: Layer,
    pub severity: Severity,
    pub path: Option<JsonPath>,
    /// 1-based line in the draft, when known.
    pub line: Option<usize>,
    pub message: String,
}

/// Which contract a document follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocKind {
    /// `hack.config.json` with `schema_version`: the native format.
    Native,
    /// `hack.config.json` without `schema_version`: settings and lifecycle,
    /// with services in `docker-compose.yml`.
    Legacy,
}

impl DocKind {
    /// Decide by `schema_version`, not by which files exist.
    pub fn detect(root: &Node) -> Self {
        if root.get(&JsonPath::parse("/schema_version")).is_some() {
            Self::Native
        } else {
            Self::Legacy
        }
    }
}

/// Syntax plus local checks.
pub fn check(text: &str) -> Vec<Issue> {
    match json::parse(text) {
        Err(error) => vec![Issue {
            layer: Layer::Syntax,
            severity: Severity::Error,
            path: None,
            line: Some(error.line),
            message: error.to_string(),
        }],
        Ok(root) if !matches!(root.kind, Kind::Object(_)) => vec![Issue {
            layer: Layer::Syntax,
            severity: Severity::Error,
            path: None,
            line: Some(1),
            message: "Line 1: Hack config is an object. It starts with {.".into(),
        }],
        Ok(root) => {
            let mut checker = Checker {
                lines: Lines::new(text),
                root: &root,
                issues: Vec::new(),
                kept: [0, 0],
                unlisted: [0, 0],
            };
            match DocKind::detect(&root) {
                DocKind::Native => checker.native(),
                DocKind::Legacy => checker.legacy(),
            }
            checker.settings();
            let mut issues = checker.issues;
            // One closing line per severity, so dropped hints never block
            // Save and dropped errors always do.
            let [errors, warnings] = checker.unlisted;
            if errors > 0 {
                issues.push(Issue {
                    layer: Layer::Local,
                    severity: Severity::Error,
                    path: None,
                    line: None,
                    message: format!("{errors} more problems aren't listed. Fix these first."),
                });
            }
            if warnings > 0 {
                issues.push(Issue {
                    layer: Layer::Local,
                    severity: Severity::Warning,
                    path: None,
                    line: None,
                    message: format!("{warnings} more hints aren't listed."),
                });
            }
            issues
        }
    }
}

/// The fast checks for the global `hack.config.json`: it parses, it is an
/// object, and the options Global config knows hold values the CLI takes.
/// The project checks (lifecycle, services) don't apply to it.
pub fn check_global(text: &str) -> Vec<Issue> {
    let root = match json::parse(text) {
        Ok(root) if matches!(root.kind, Kind::Object(_)) => root,
        _ => return check(text),
    };
    let mut checker = Checker {
        lines: Lines::new(text),
        root: &root,
        issues: Vec::new(),
        kept: [0, 0],
        unlisted: [0, 0],
    };
    // A value of the wrong type gets that one error, not a second about
    // its text.
    let wrong = checker.global_types();
    let typed: Vec<super::settings::Field> = super::settings::GLOBAL_FIELDS
        .iter()
        .copied()
        .filter(|field| !wrong.contains(&field.key))
        .collect();
    checker.catalog(&typed);
    checker.issues
}

/// `migrate-db`: lowercase letters, digits and single hyphens.
pub fn canonical_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// The native compiler's name rule (`packages/config-compiler` `validate::name`).
pub fn compiler_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || (index > 0 && matches!(byte, b'-' | b'_' | b'.'))
        })
}

pub const NAME_HINT: &str = "Use lowercase letters, digits and single hyphens, such as migrate-db.";

const HOOK_STAGES: [&str; 4] = [
    "/host/up/before",
    "/host/up/after",
    "/host/down/before",
    "/host/down/after",
];
const LEGACY_STAGES: [&str; 4] = [
    "/lifecycle/up/before",
    "/lifecycle/up/after",
    "/lifecycle/down/before",
    "/lifecycle/down/after",
];

/// Checks run on every refresh, so for a large file each lookup stays
/// cheap: lines come from an index, and entries are checked through the
/// nodes already in hand. An issue never resolves its path from the root,
/// which would rescan every top-level key once per issue; the root is
/// searched only a fixed number of times, for the sections themselves.
struct Checker<'a> {
    lines: Lines<'a>,
    root: &'a Node,
    issues: Vec<Issue>,
    /// Errors and warnings kept, up to [`MAX_ISSUES`] each.
    kept: [usize; 2],
    /// Errors and warnings past the cap, counted but not kept.
    unlisted: [usize; 2],
}

/// A file can hold far more problems than anyone reads (a 4 MiB file fits
/// over a million empty steps), so only this many errors and this many
/// warnings are kept; the rest are counted in a closing line each.
pub const MAX_ISSUES: usize = 200;

impl Checker<'_> {
    /// An error at `path`, whose node (if it exists) the caller holds.
    fn error_at(&mut self, path: JsonPath, node: Option<&Node>, message: impl Into<String>) {
        self.issue_at(path, node, Severity::Error, message);
    }

    fn issue_at(
        &mut self,
        path: JsonPath,
        node: Option<&Node>,
        severity: Severity,
        message: impl Into<String>,
    ) {
        let at = usize::from(severity != Severity::Error);
        if self.kept[at] >= MAX_ISSUES {
            self.unlisted[at] += 1;
            return;
        }
        self.kept[at] += 1;
        let line = node.map(|node| self.lines.line(node.span.start));
        self.issues.push(Issue {
            layer: Layer::Local,
            severity,
            path: Some(path),
            line,
            message: message.into(),
        });
    }

    fn native(&mut self) {
        let mut names = BTreeSet::new();
        for stage in HOOK_STAGES {
            let stage = JsonPath::parse(stage);
            let Some(items) = self.root.get(&stage).map(Node::items) else {
                continue;
            };
            for (index, hook) in items.iter().enumerate() {
                let path = stage.index(index);
                let name = hook.get(&JsonPath::parse("/name"));
                match name.and_then(Node::as_str) {
                    Some(text) => self.step_name(&path.key("name"), name, text, &mut names),
                    None => self.error_at(
                        path.key("name"),
                        name,
                        "Add a name. ".to_owned() + NAME_HINT,
                    ),
                }
                self.native_command(&path, hook);
            }
        }
        let processes = JsonPath::parse("/host/processes");
        if let Some(members) = self.root.get(&processes).map(Node::members) {
            for member in members {
                let path = processes.key(member.key.clone());
                self.step_name(&path, Some(&member.value), &member.key, &mut names);
                self.native_command(&path, &member.value);
                let ports = path.key("singleton").key("ports");
                self.ports(
                    &ports,
                    member.value.get(&JsonPath::parse("/singleton/ports")),
                );
            }
        }
        let services = self.names("/services");
        let jobs = self.names("/jobs");
        for (group, kind) in [("/services", "service"), ("/jobs", "job")] {
            let group = JsonPath::parse(group);
            let Some(members) = self.root.get(&group).map(Node::members) else {
                continue;
            };
            for member in members {
                let depends = group.key(member.key.clone()).key("depends_on");
                let Some(items) = member
                    .value
                    .get(&JsonPath::parse("/depends_on"))
                    .map(Node::items)
                else {
                    continue;
                };
                for (index, dependency) in items.iter().enumerate() {
                    let (field, known, noun) =
                        if let Some(name) = dependency.get(&JsonPath::parse("/service")) {
                            (name, &services, "service")
                        } else if let Some(name) = dependency.get(&JsonPath::parse("/job")) {
                            (name, &jobs, "job")
                        } else {
                            continue;
                        };
                    if let Some(name) = field.as_str()
                        && !known.contains(name)
                    {
                        let key = if noun == "service" { "service" } else { "job" };
                        self.error_at(
                            depends.index(index).key(key),
                            Some(field),
                            format!("There's no {noun} called {name} in this file. {kind} {} can't depend on it.", member.key),
                        );
                    }
                }
            }
        }
        let routes = JsonPath::parse("/routes/http");
        if let Some(members) = self.root.get(&routes).map(Node::members) {
            for member in members {
                let path = routes.key(member.key.clone());
                let service = member.value.get(&JsonPath::parse("/service"));
                if let Some(name) = service.and_then(Node::as_str)
                    && !services.contains(name)
                {
                    self.error_at(
                        path.key("service"),
                        service,
                        format!("There's no service called {name} in this file."),
                    );
                }
                self.port(
                    &path.key("port"),
                    member.value.get(&JsonPath::parse("/port")),
                );
            }
        }
    }

    /// The supervisor starts persistent `up.before` hooks, then
    /// `lifecycle.processes`, then persistent `startup[]` entries, each by
    /// name, and skips a name that already started. Flag the entry a clash
    /// silences; when that is a read-only startup entry, flag the editable
    /// step that took its name instead.
    fn process_names(&mut self) {
        let root = self.root;
        // Arrays are read once, then indexed.
        let items = |array: &JsonPath| root.get(array).map(Node::items).unwrap_or_default();
        let mut order: Vec<(JsonPath, &Node, String, bool)> = Vec::new();
        let hooks = JsonPath::parse("/lifecycle/up/before");
        let hook_items = items(&hooks);
        for (index, name) in lifecycle_hook_names(root) {
            let (path, node) = named_entry(&hooks, hook_items, index);
            order.push((path, node, name, false));
        }
        let processes = JsonPath::parse("/lifecycle/processes");
        for (index, process) in items(&processes).iter().enumerate() {
            let Some(node) = process.get(&JsonPath::parse("/name")) else {
                continue;
            };
            if let Some(name) = node.as_str().map(str::trim).filter(|name| !name.is_empty()) {
                order.push((
                    processes.index(index).key("name"),
                    node,
                    name.to_owned(),
                    false,
                ));
            }
        }
        let startup = JsonPath::parse("/startup");
        let startup_items = items(&startup);
        for (index, name) in startup_process_names(root) {
            let (path, node) = named_entry(&startup, startup_items, index);
            order.push((path, node, name, true));
        }
        let mut first: HashMap<&str, usize> = HashMap::new();
        let mut flagged: HashSet<usize> = HashSet::new();
        for (at, (_, _, name, from_startup)) in order.iter().enumerate() {
            let Some(&earlier) = first.get(name.as_str()) else {
                first.insert(name, at);
                continue;
            };
            let earlier_startup = order[earlier].3;
            let (target, message) = if *from_startup && !earlier_startup {
                (
                    earlier,
                    format!("An older startup entry already runs as {name}."),
                )
            } else if *from_startup {
                (at, format!("Another startup entry already runs as {name}."))
            } else {
                (at, format!("Another process is already called {name}."))
            };
            if flagged.insert(target) {
                let (path, node, ..) = &order[target];
                self.error_at(path.clone(), Some(node), message);
            }
        }
    }

    fn names(&self, pointer: &str) -> BTreeSet<String> {
        self.root
            .get(&JsonPath::parse(pointer))
            .map(|node| {
                node.members()
                    .iter()
                    .map(|member| member.key.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The compiler's own rule blocks Save. The stricter canonical form is a
    /// hint only, so a file the compiler accepts can always be saved.
    fn step_name(
        &mut self,
        path: &JsonPath,
        node: Option<&Node>,
        name: &str,
        names: &mut BTreeSet<String>,
    ) {
        if !compiler_name(name) {
            self.error_at(
                path.clone(),
                node,
                "Use up to 63 lowercase letters, digits, hyphens, underscores or dots, starting with a letter or digit.",
            );
        } else if !names.insert(name.to_owned()) {
            self.error_at(
                path.clone(),
                node,
                format!("Another step is already called {name}."),
            );
        }
        if compiler_name(name) && !canonical_name(name) {
            self.issue_at(path.clone(), node, Severity::Warning, NAME_HINT);
        }
    }

    fn native_command(&mut self, path: &JsonPath, step: &Node) {
        let command = path.key("command");
        let Some(node) = step.get(&JsonPath::parse("/command")) else {
            self.error_at(command, None, "Add a command.");
            return;
        };
        let empty = if let Some(exec) = node.get(&JsonPath::parse("/exec")) {
            exec.items().is_empty()
                || exec
                    .items()
                    .first()
                    .and_then(Node::as_str)
                    .is_none_or(|program| program.trim().is_empty())
        } else if let Some(shell) = node.get(&JsonPath::parse("/shell")) {
            shell.as_str().is_none_or(|shell| shell.trim().is_empty())
        } else {
            false
        };
        if empty {
            self.error_at(command, Some(node), "Add a command.");
        }
    }

    fn legacy(&mut self) {
        let mut stages: Vec<JsonPath> = LEGACY_STAGES
            .iter()
            .map(|stage| JsonPath::parse(stage))
            .collect();
        stages.push(JsonPath::parse("/lifecycle/processes"));
        stages.push(JsonPath::parse("/startup"));
        for stage in stages {
            let Some(items) = self.root.get(&stage).map(Node::items) else {
                continue;
            };
            for (index, step) in items.iter().enumerate() {
                let path = stage.index(index);
                if let Kind::String(command) = &step.kind {
                    if command.trim().is_empty() {
                        self.error_at(path, Some(step), "Add a command.");
                    }
                    continue;
                }
                for key in ["run", "command"] {
                    if let Some(command) = step.get(&JsonPath::parse(&format!("/{key}")))
                        && command
                            .as_str()
                            .is_some_and(|command| command.trim().is_empty())
                    {
                        self.error_at(path.key(key), Some(command), "Add a command.");
                    }
                }
                self.ports(
                    &path.key("singleton").key("ports"),
                    step.get(&JsonPath::parse("/singleton/ports")),
                );
            }
        }
        // The CLI skips a process without a name (parseLifecycleProcess).
        // A clash in the supervisor's namespace is checked below with the
        // hooks and startup entries.
        let processes = JsonPath::parse("/lifecycle/processes");
        let root = self.root;
        let items = root.get(&processes).map(Node::items).unwrap_or_default();
        for (index, process) in items.iter().enumerate() {
            let name = process.get(&JsonPath::parse("/name"));
            if name
                .and_then(Node::as_str)
                .is_some_and(|name| !name.trim().is_empty())
            {
                continue;
            }
            let (at, node) = match name {
                Some(name) => (processes.index(index).key("name"), name),
                None => (processes.index(index), process),
            };
            self.error_at(
                at,
                Some(node),
                "Add a name. Hack skips a process without one.",
            );
        }
        self.process_names();
        let helpers = JsonPath::parse("/lifecycle/sharedHelpers");
        let root = self.root;
        let items = root.get(&helpers).map(Node::items).unwrap_or_default();
        for (index, helper) in items.iter().enumerate() {
            let path = helpers.index(index);
            self.port(&path.key("port"), helper.get(&JsonPath::parse("/port")));
            if let Some(command) = helper.get(&JsonPath::parse("/command"))
                && command.items().is_empty()
            {
                self.error_at(path.key("command"), Some(command), "Add a command.");
            }
        }
    }

    /// Settings the form edits, checked as the compiler checks them (both
    /// formats use the same keys). A value the form can't show (a wrong
    /// type) is left to the CLI, which names the expected type.
    fn settings(&mut self) {
        self.catalog(super::settings::FIELDS);
    }

    /// The JSON type each global option needs, as the CLI parses it: there
    /// is no CLI check of the global file, so a wrong type is caught here.
    /// Every object on the way to an option must be an object too.
    fn global_types(&mut self) -> Vec<&'static str> {
        let root = self.root;
        let mut wrong = Vec::new();
        let mut parents: Vec<JsonPath> = Vec::new();
        for field in super::settings::GLOBAL_FIELDS {
            let segments: Vec<&str> = field.key.split('.').collect();
            for depth in 1..segments.len() {
                let path = JsonPath::parse(&format!("/{}", segments[..depth].join("/")));
                if parents.contains(&path) {
                    continue;
                }
                if let Some(node) = root.get(&path)
                    && !matches!(node.kind, Kind::Object(_))
                {
                    self.error_at(path.clone(), Some(node), "Use an object here.");
                }
                parents.push(path);
            }
            let path = field.path();
            let Some(node) = root.get(&path) else {
                continue;
            };
            let message = match (field.control, &node.kind) {
                (super::settings::Control::Switch, Kind::Bool(_)) => continue,
                // `logging.enabled` also takes the strings true and false.
                (super::settings::Control::Switch, Kind::String(text))
                    if field.key == "logging.enabled"
                        && matches!(text.as_str(), "true" | "false") =>
                {
                    continue;
                }
                (super::settings::Control::Switch, _) => "Use true or false.",
                (super::settings::Control::Number { .. }, Kind::Number(_)) => continue,
                (super::settings::Control::Number { .. }, _) => {
                    "Use a whole number, without quotes."
                }
                (_, Kind::String(_)) => continue,
                _ => "Use text in quotes.",
            };
            wrong.push(field.key);
            self.error_at(path, Some(node), message);
        }
        wrong
    }

    fn catalog(&mut self, fields: &[super::settings::Field]) {
        let root = self.root;
        for field in fields {
            let path = field.path();
            let Some(node) = root.get(&path) else {
                continue;
            };
            let text = match node.as_str() {
                Some(text) => text.to_owned(),
                None => match node.to_value().as_u64() {
                    Some(number) => number.to_string(),
                    None => continue,
                },
            };
            if let Some(message) = super::settings::problem(*field, &text) {
                self.error_at(path, Some(node), message);
            }
        }
    }

    fn ports(&mut self, path: &JsonPath, node: Option<&Node>) {
        for (index, item) in node.map(Node::items).unwrap_or_default().iter().enumerate() {
            self.port(&path.index(index), Some(item));
        }
    }

    fn port(&mut self, path: &JsonPath, node: Option<&Node>) {
        let Some(node) = node else {
            return;
        };
        let valid = node
            .to_value()
            .as_u64()
            .is_some_and(|port| (1..=65_535).contains(&port));
        if !valid {
            self.error_at(path.clone(), Some(node), "Use a port from 1 to 65535.");
        }
    }
}

/// What the CLI said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CliCheck {
    /// The CLI checked the file and found nothing.
    Valid,
    Problems(Vec<Issue>),
    /// The CLI couldn't run or answered something the app doesn't read.
    /// Never shown as valid.
    Unavailable(String),
}

#[derive(Deserialize)]
struct Envelope {
    ok: bool,
    #[serde(default)]
    diagnostics: Vec<Diagnostic>,
    error: Option<Failure>,
}

#[derive(Deserialize)]
struct Diagnostic {
    #[serde(default)]
    pointer: String,
    line: Option<usize>,
    message: String,
}

#[derive(Deserialize)]
struct Failure {
    #[serde(default)]
    code: String,
    message: String,
}

const TIMEOUT: Duration = Duration::from_secs(30);

static CHECKS: AtomicU64 = AtomicU64::new(0);

/// Check a native draft before it is saved. The draft goes to a hidden file
/// beside the real one, so relative paths in it resolve the same way, and the
/// file is removed afterwards.
pub fn check_native_draft(runner: &CliRunner, target: &Path, text: &str) -> CliCheck {
    let Some(dir) = target.parent() else {
        return CliCheck::Unavailable("The config file has no folder.".into());
    };
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let temp = dir.join(format!(
        ".hack.config.json.check-{}-{nonce:x}-{}",
        std::process::id(),
        CHECKS.fetch_add(1, Ordering::Relaxed)
    ));
    // A new private file only: never follow or reuse something already at
    // that name.
    if write_new_private(&temp, text).is_err() {
        return CliCheck::Unavailable("Hack couldn't write a temporary copy to check.".into());
    }
    let Some(temp_arg) = temp.to_str() else {
        let _ = fs::remove_file(&temp);
        return CliCheck::Unavailable("The config path isn't valid text.".into());
    };
    let result = run(
        runner,
        &["config", "validate", "--json", "--file", temp_arg],
        dir,
    );
    let _ = fs::remove_file(&temp);
    result
}

fn write_new_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    let result = file.write_all(text.as_bytes());
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

/// Check a saved legacy project, from its checkout.
pub fn check_checkout(runner: &CliRunner, checkout: &Path) -> CliCheck {
    let Some(path) = checkout.to_str() else {
        return CliCheck::Unavailable("The checkout path isn't valid text.".into());
    };
    run(
        runner,
        &["config", "validate", "--json", "--path", path],
        checkout,
    )
}

/// Run a check from `cwd`. The runner's own path argument would add
/// `--path`, which `--file` refuses, so the folder is the working
/// directory instead; callers pass any `--path` themselves.
fn run(runner: &CliRunner, args: &[&str], cwd: &Path) -> CliCheck {
    let runner = runner
        .clone()
        .with_cwd(cwd)
        .with_env("HACK_DAEMON_AUTOSTART_DISABLE", "1");
    match runner.run_raw(args, None, TIMEOUT) {
        Ok((stdout, _, _)) => read_result(&stdout),
        Err(_) => {
            CliCheck::Unavailable("Hack couldn't run the check. Check the selected CLI.".into())
        }
    }
}

/// Read `hack config validate --json` output.
pub fn read_result(stdout: &str) -> CliCheck {
    let Ok(envelope) = serde_json::from_str::<Envelope>(stdout.trim()) else {
        return CliCheck::Unavailable(
            "Hack's check didn't return a result the app can read.".into(),
        );
    };
    if envelope.ok {
        return CliCheck::Valid;
    }
    if let Some(error) = envelope.error {
        // A legacy-format file (no schema_version) in a checkout without a
        // Compose file, as when a project is half set up or mid-conversion:
        // `--path` can't check that shape. It isn't a problem in the file, so
        // say so plainly instead of blocking on the CLI's wording.
        if error.code == "E_NATIVE_PROJECT_UNSUPPORTED" {
            return CliCheck::Unavailable(NOT_CHECKABLE.into());
        }
        return CliCheck::Problems(vec![Issue {
            layer: Layer::Cli,
            severity: Severity::Error,
            path: None,
            line: None,
            message: error.message,
        }]);
    }
    CliCheck::Problems(
        envelope
            .diagnostics
            .into_iter()
            .map(|diagnostic| Issue {
                layer: Layer::Cli,
                severity: Severity::Error,
                path: (!diagnostic.pointer.is_empty() && diagnostic.pointer != "/")
                    .then(|| JsonPath::parse(&diagnostic.pointer)),
                line: diagnostic.line,
                message: diagnostic.message,
            })
            .collect(),
    )
}

/// What Config says when the CLI can't check this project's shape.
pub const NOT_CHECKABLE: &str =
    "Not checked: this file has no schema_version and the checkout has no docker-compose.yml.";

/// Errors block Save; warnings don't.
pub fn blocks_save(issues: &[Issue]) -> bool {
    issues.iter().any(|issue| issue.severity == Severity::Error)
}

/// Where an issue about entry `index` of `array` points: its `name` if
/// written, else the entry itself.
fn named_entry<'n>(array: &JsonPath, items: &'n [Node], index: usize) -> (JsonPath, &'n Node) {
    let entry = &items[index];
    match entry.get(&JsonPath::parse("/name")) {
        Some(name) => (array.index(index).key("name"), name),
        None => (array.index(index), entry),
    }
}

/// The names the CLI starts persistent legacy `lifecycle.up.before` hooks
/// under, by index in `up.before`. Mirrors `parseLifecycleCommand` then
/// `resolveLifecycleCommandServiceName`: an entry without a non-blank
/// `command` is dropped; the name is trimmed and kept when non-empty, else
/// `hook-{n}`, n being the hook's 1-based position among those kept.
pub fn lifecycle_hook_names(root: &Node) -> Vec<(usize, String)> {
    let mut kept = 0;
    let mut names = Vec::new();
    for (index, entry) in root
        .get(&JsonPath::parse("/lifecycle/up/before"))
        .map(Node::items)
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let command = match &entry.kind {
            Kind::String(line) => Some(line.trim().to_owned()),
            _ => entry
                .get(&JsonPath::parse("/command"))
                .and_then(Node::as_str)
                .map(|command| command.trim().to_owned()),
        };
        if command.is_none_or(|command| command.is_empty()) {
            continue;
        }
        kept += 1;
        let persistent = entry
            .get(&JsonPath::parse("/persistent"))
            .is_some_and(|flag| flag.to_value() == serde_json::Value::Bool(true));
        if !persistent {
            continue;
        }
        let name = entry
            .get(&JsonPath::parse("/name"))
            .and_then(Node::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map_or_else(|| format!("hook-{kept}"), ToOwned::to_owned);
        names.push((index, name));
    }
    names
}

/// The process names the CLI gives persistent legacy `startup[]` entries,
/// by index in `startup[]`. Mirrors `parseStartupEntry` then
/// `mapStartupEntriesToLifecycle`: an entry without a non-blank `run` (or,
/// when `run` isn't a string, `command`) is dropped; the name is trimmed and
/// kept only when non-empty, else `startup-{k}`, k counting the persistent
/// entries kept so far from 1.
pub fn startup_process_names(root: &Node) -> Vec<(usize, String)> {
    let field = |entry: &Node, key: &str| {
        entry
            .get(&JsonPath::parse(&format!("/{key}")))
            .and_then(Node::as_str)
            .map(|value| value.trim().to_owned())
    };
    let mut generated = 0;
    let mut names = Vec::new();
    for (index, entry) in root
        .get(&JsonPath::parse("/startup"))
        .map(Node::items)
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        let persistent = entry
            .get(&JsonPath::parse("/persistent"))
            .is_some_and(|flag| flag.to_value() == serde_json::Value::Bool(true));
        let run = field(entry, "run").or_else(|| field(entry, "command"));
        if !persistent || run.is_none_or(|run| run.is_empty()) {
            continue;
        }
        generated += 1;
        let name = field(entry, "name")
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("startup-{generated}"));
        names.push((index, name));
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_checks_use_the_global_catalog_only() {
        let issues = check_global(
            r#"{ "default_domain": "localhost", "controlPlane": { "gateway": { "port": "x" } },
                "lifecycle": { "up": [""] } }"#,
        );
        let messages: Vec<&str> = issues.iter().map(|issue| issue.message.as_str()).collect();
        assert_eq!(issues.len(), 2, "{messages:?}");
        assert!(issues.iter().all(|issue| issue.severity == Severity::Error));
        assert!(check_global(r#"{ "sessions": { "mux": "tmux" } }"#).is_empty());
        // Types the CLI refuses, with no CLI check to catch them.
        for wrong in [
            r#"{ "default_domain": false }"#,
            r#"{ "controlPlane": { "gateway": { "port": "7788" } } }"#,
            r#"{ "controlPlane": { "daemon": { "autoStart": "yes" } } }"#,
            r#"{ "controlPlane": { "gateway": 1 } }"#,
        ] {
            assert_eq!(check_global(wrong).len(), 1, "{wrong}");
        }
        assert!(check_global(r#"{ "logging": { "enabled": "true" } }"#).is_empty());
        assert_eq!(check_global("[1]").len(), 1);
    }

    #[test]
    fn checks_run_from_the_folder_with_only_the_flags_they_pass() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!(
            "hack-validate-argv-{}-{}",
            std::process::id(),
            CHECKS.fetch_add(1, Ordering::Relaxed)
        ));
        let project = dir.join("p/.hack");
        fs::create_dir_all(&project).unwrap();
        let log = dir.join("argv");
        let cli = dir.join("hack");
        fs::write(
            &cli,
            format!(
                "#!/bin/sh\n{{ pwd; printf '%s\\n' \"$@\"; }} > '{}'\necho '{{\"ok\":true}}'\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
        let runner = CliRunner::new(&cli);
        let target = project.join("hack.config.json");
        assert_eq!(check_native_draft(&runner, &target, "{}"), CliCheck::Valid);
        let seen = fs::read_to_string(&log).unwrap();
        let mut lines = seen.lines();
        assert_eq!(
            fs::canonicalize(lines.next().unwrap()).unwrap(),
            fs::canonicalize(&project).unwrap()
        );
        let args: Vec<&str> = lines.collect();
        assert!(args.contains(&"--file"), "{args:?}");
        assert!(!args.contains(&"--path"), "{args:?}");
        let checkout = dir.join("p");
        assert_eq!(check_checkout(&runner, &checkout), CliCheck::Valid);
        let seen = fs::read_to_string(&log).unwrap();
        assert_eq!(
            seen.lines().filter(|line| *line == "--path").count(),
            1,
            "{seen}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_project_the_cli_cannot_check_reads_plainly_and_never_blocks() {
        let stdout = r#"{"transport_version":1,"ok":false,"error":{"code":"E_NATIVE_PROJECT_UNSUPPORTED","message":"Project-aware native validation requires an exact native input family"}}"#;
        assert_eq!(
            read_result(stdout),
            CliCheck::Unavailable(NOT_CHECKABLE.into())
        );
        // Any other refusal is still the CLI's own problem, shown as such.
        let other =
            r#"{"ok":false,"error":{"code":"E_CONFIG_INVALID","message":"Use a project name."}}"#;
        assert!(matches!(read_result(other), CliCheck::Problems(_)));
    }

    #[test]
    fn hints_past_the_cap_never_block_save() {
        // 300 names the compiler accepts but the canonical form doesn't:
        // hints only, so the closing line is a hint too.
        let processes: Vec<String> = (0..300)
            .map(|i| format!("\"p_{i}\": {{\"command\": {{\"shell\": \"x\"}}}}"))
            .collect();
        let text = format!(
            "{{\"schema_version\": 1, \"host\": {{\"processes\": {{{}}}}}}}",
            processes.join(",")
        );
        let issues = check(&text);
        assert_eq!(issues.len(), MAX_ISSUES + 1);
        assert!(
            issues
                .iter()
                .all(|issue| issue.severity == Severity::Warning)
        );
        assert!(issues[MAX_ISSUES].message.starts_with("100 more hints"));
    }

    #[test]
    fn legacy_checks_never_rescan_the_root_per_entry() {
        // Many top-level keys, then many helpers and steps with problems:
        // each issue uses the node in hand, not a lookup from the root.
        let n = 60_000;
        let keys: Vec<String> = (0..n).map(|i| format!("\"k{i}\": {i}")).collect();
        let helpers: Vec<&str> = vec!["{\"port\": 0, \"command\": []}"; n];
        let steps: Vec<&str> = vec!["\" \""; n];
        let text = format!(
            "{{{}, \"lifecycle\": {{\"sharedHelpers\": [{}], \"up\": {{\"before\": [{}]}}}}}}",
            keys.join(","),
            helpers.join(","),
            steps.join(",")
        );
        let started = std::time::Instant::now();
        let issues = check(&text);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // Only the first problems are kept; the rest are one closing line.
        assert_eq!(issues.len(), MAX_ISSUES + 1);
        assert!(
            issues[..MAX_ISSUES]
                .iter()
                .all(|issue| issue.line == Some(1))
        );
        let more = issues.last().unwrap();
        assert_eq!(more.path, None);
        assert!(
            more.message
                .starts_with(&format!("{} more problems", 3 * n - MAX_ISSUES))
        );
    }

    #[test]
    fn native_checks_scale_with_the_file() {
        // Members are checked through their own nodes: no per-member lookup
        // from the root, so many processes and services stay linear.
        let n = 30_000;
        let processes: Vec<String> = (0..n)
            .map(|i| format!("\"p{i}\": {{\"command\": {{\"shell\": \"x\"}}, \"singleton\": {{\"ports\": [0]}}}}"))
            .collect();
        let services: Vec<String> = (0..n)
            .map(|i| format!("\"s{i}\": {{\"depends_on\": [{{\"service\": \"gone\"}}]}}"))
            .collect();
        let text = format!(
            "{{\"schema_version\": 1, \"host\": {{\"processes\": {{{}}}}},\n\"services\": {{{}}}}}",
            processes.join(",\n"),
            services.join(",\n")
        );
        let started = std::time::Instant::now();
        let issues = check(&text);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(issues.len(), MAX_ISSUES + 1);
        // The last kept issue is the 200th bad port, at its own line.
        let port = text.match_indices("[0]").nth(MAX_ISSUES - 1).unwrap().0 + 1;
        assert_eq!(
            issues[MAX_ISSUES - 1].line,
            Some(json::line_col(&text, port).0)
        );
        assert!(
            issues[MAX_ISSUES]
                .message
                .starts_with(&format!("{} more", 2 * n - MAX_ISSUES))
        );
    }

    const NATIVE: &str = r#"{
  "schema_version": 1,
  "name": "acme-web",
  "services": {
    "api": { "image": "ghcr.io/acme/api:dev", "depends_on": [{ "service": "db", "condition": "healthy" }] },
    "web": { "image": "ghcr.io/acme/web:dev" }
  },
  "routes": { "http": { "api": { "service": "api", "port": 70000, "hostname": "api" } } },
  "host": {
    "up": { "before": [
      { "name": "Migrate DB", "command": { "exec": ["bun", "run", "db:migrate"] } },
      { "name": "seed", "command": { "shell": "  " } }
    ] },
    "processes": {
      "seed": { "command": { "exec": ["bun", "run", "dev"] }, "singleton": { "ports": [0] } }
    }
  }
}"#;

    fn messages(text: &str) -> Vec<(String, Option<usize>, String)> {
        check(text)
            .into_iter()
            .map(|issue| {
                (
                    issue.path.map(|path| path.to_string()).unwrap_or_default(),
                    issue.line,
                    issue.message,
                )
            })
            .collect()
    }

    #[test]
    fn native_local_checks_cover_names_commands_ports_and_references() {
        let found = messages(NATIVE);
        let has = |path: &str, needle: &str| {
            found
                .iter()
                .any(|(at, _, message)| at == path && message.contains(needle))
        };
        assert!(has("/host/up/before/0/name", "lowercase"));
        assert!(has("/host/up/before/1/command", "Add a command"));
        assert!(has("/host/processes/seed", "already called seed"));
        assert!(has("/host/processes/seed/singleton/ports/0", "1 to 65535"));
        assert!(has("/routes/http/api/port", "1 to 65535"));
        assert!(has(
            "/services/api/depends_on/0/service",
            "no service called db"
        ));
        assert_eq!(found.len(), 6, "{found:#?}");
        // Lines point at the value.
        let port = found
            .iter()
            .find(|(at, ..)| at == "/routes/http/api/port")
            .unwrap();
        assert_eq!(port.1, Some(8));
    }

    #[test]
    fn legacy_checks_skip_native_rules() {
        let legacy = r#"{
  "lifecycle": {
    "up": { "before": [{ "name": "Migrate DB", "run": "" }] },
    "sharedHelpers": [{ "name": "proxy", "command": [], "port": 0, "upstream": "x" }]
  },
  "startup": ["", { "command": "bun dev", "singleton": { "ports": [99999] } }]
}"#;
        let found = messages(legacy);
        assert_eq!(found.len(), 5, "{found:#?}");
        assert!(
            found
                .iter()
                .all(|(_, _, message)| !message.contains("lowercase"))
        );
    }

    #[test]
    fn a_legacy_process_needs_a_name() {
        let text = r#"{"lifecycle": {"processes": [{"name": "", "command": "x"}, {"command": "y"}, {"name": "ok", "command": "z"}]}}"#;
        let found = messages(text);
        assert_eq!(found.len(), 2, "{found:#?}");
        assert!(
            found
                .iter()
                .all(|(_, _, message)| message.starts_with("Add a name"))
        );
        assert_eq!(found[0].0, "/lifecycle/processes/0/name");
        assert_eq!(found[1].0, "/lifecycle/processes/1");
        let twice = r#"{"lifecycle": {"processes": [{"name": "dev", "command": "x"}, {"name": "dev", "command": "y"}]}}"#;
        let found = messages(twice);
        assert_eq!(found.len(), 1, "{found:#?}");
        assert_eq!(found[0].0, "/lifecycle/processes/1/name");
        assert!(found[0].2.contains("already called dev"));
    }

    #[test]
    fn legacy_process_names_scale_with_the_file() {
        // First occurrences are a map lookup, not a scan of earlier names.
        let n = 30_000;
        let hooks: Vec<String> = (0..n)
            .map(|i| format!("{{\"command\": \"h\", \"persistent\": true, \"name\": \"h{i}\"}}"))
            .collect();
        let processes: Vec<String> = (0..n)
            .map(|i| format!("{{\"name\": \"p{i}\", \"command\": \"x\"}}"))
            .collect();
        // Many top-level keys too: no entry is looked up from the root.
        let keys: Vec<String> = (0..n).map(|i| format!("\"k{i}\": {i}")).collect();
        let text = format!(
            "{{{}, \"lifecycle\": {{\"up\": {{\"before\": [{}]}}, \"processes\": [{}, {{\"name\": \"h7\", \"command\": \"y\"}}, {{\"command\": \"z\"}}]}}}}",
            keys.join(","),
            hooks.join(","),
            processes.join(",")
        );
        let root = json::parse(&text).unwrap();
        let started = std::time::Instant::now();
        let found = messages(&text);
        let steps = super::super::lifecycle::read(&root, DocKind::Legacy);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(found.len(), 2, "{found:#?}");
        assert_eq!(found[0].0, format!("/lifecycle/processes/{}", n + 1));
        assert_eq!(found[1].0, format!("/lifecycle/processes/{n}/name"));
        assert_eq!(steps.len(), 2 * n + 2);
    }

    #[test]
    fn persistent_hooks_share_the_process_namespace() {
        // Persistent up.before hooks start first, as `name` or `hook-{n}`
        // (n counts the kept hooks); a process with that name never starts.
        let text = r#"{"lifecycle": {"up": {"before": [{"command": " "}, "aws sso login", {"command": "a", "persistent": true}, {"name": " db ", "command": "b", "persistent": true}]},
          "processes": [{"name": "hook-2", "command": "x"}, {"name": "db", "command": "y"}, {"name": "hook-1", "command": "z"}]}}"#;
        let found: Vec<_> = messages(text)
            .into_iter()
            .filter(|(_, _, message)| message.contains("already"))
            .collect();
        assert_eq!(found.len(), 2, "{found:#?}");
        assert_eq!(found[0].0, "/lifecycle/processes/0/name");
        assert_eq!(found[1].0, "/lifecycle/processes/1/name");
        let root = json::parse(text).unwrap();
        assert_eq!(
            lifecycle_hook_names(&root),
            [(2, "hook-2".to_owned()), (3, "db".to_owned())]
        );
        // A hook renamed to a process's name silences that process.
        let renamed = r#"{"lifecycle": {"up": {"before": [{"name": "web", "command": "a", "persistent": true}]}, "processes": [{"name": "web", "command": "x"}]}}"#;
        let found = messages(renamed);
        assert_eq!(found.len(), 1, "{found:#?}");
        assert_eq!(found[0].0, "/lifecycle/processes/0/name");
    }

    #[test]
    fn a_legacy_process_cannot_take_a_startup_entrys_name() {
        // The CLI runs persistent startup entries after lifecycle processes,
        // as `startup-{k}` when unnamed; a clash means the entry never runs.
        let text = r#"{"startup": [{"run": "a"}, {"run": "b", "persistent": true}, {"run": "c", "persistent": true, "name": "web"}],
          "lifecycle": {"processes": [{"name": "startup-1", "command": "x"}, {"name": "web", "command": "y"}, {"name": "startup-2", "command": "z"}]}}"#;
        let found = messages(text);
        assert_eq!(found.len(), 2, "{found:#?}");
        assert_eq!(found[0].0, "/lifecycle/processes/0/name");
        assert!(found[0].2.contains("already runs as startup-1"));
        assert_eq!(found[1].0, "/lifecycle/processes/1/name");
        // As the CLI parses them: a blank name is generated, a name is
        // trimmed, and an entry with no command is dropped before counting.
        let parsed = r#"{"startup": [{"run": " ", "persistent": true}, {"run": "a", "persistent": true, "name": "  "}, {"command": "b", "persistent": true, "name": " web "}],
          "lifecycle": {"processes": [{"name": "startup-1", "command": "x"}, {"name": "web", "command": "y"}, {"name": "startup-2", "command": "z"}]}}"#;
        let found = messages(parsed);
        assert_eq!(found.len(), 3, "{found:#?}");
        assert_eq!(found[0].0, "/startup/0/run");
        assert_eq!(found[1].0, "/lifecycle/processes/0/name");
        assert_eq!(found[2].0, "/lifecycle/processes/1/name");
        let root = json::parse(parsed).unwrap();
        assert_eq!(
            startup_process_names(&root),
            [(1, "startup-1".to_owned()), (2, "web".to_owned())]
        );
    }

    #[test]
    fn syntax_errors_are_one_issue_with_a_line() {
        let issues = check("{\n  \"a\": 1\n  \"b\": 2\n}");
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].layer, Layer::Syntax);
        assert_eq!(issues[0].line, Some(2));
        assert!(blocks_save(&issues));
    }

    #[test]
    fn a_root_that_is_not_an_object_blocks_save() {
        for text in ["[1, 2]", "\"x\"", "null"] {
            let issues = check(text);
            assert_eq!(issues.len(), 1, "{text}");
            assert!(blocks_save(&issues));
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_draft_check_never_writes_through_an_existing_name() {
        let dir = std::env::temp_dir().join(format!("hack-check-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("victim");
        fs::write(&target, "keep").unwrap();
        let planted = dir.join("planted");
        std::os::unix::fs::symlink(&target, &planted).unwrap();
        assert!(write_new_private(&planted, "draft").is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_the_compiler_accepts_never_block_save() {
        let text = r#"{"schema_version": 1, "name": "x", "host": {"up": {"before": [
            {"name": "migrate_db", "command": {"shell": "bun run db:migrate"}}
        ]}, "processes": {"watch.assets": {"command": {"shell": "bun run watch"}}}}}"#;
        let issues = check(text);
        assert!(!blocks_save(&issues), "{issues:#?}");
        assert_eq!(issues.len(), 2);
        assert!(
            issues
                .iter()
                .all(|issue| issue.severity == Severity::Warning)
        );
    }

    #[test]
    fn canonical_names() {
        for name in ["migrate", "migrate-db", "a1-b2"] {
            assert!(canonical_name(name), "{name}");
        }
        for name in [
            "",
            "Migrate",
            "migrate--db",
            "-a",
            "a-",
            "migrate_db",
            "a b",
        ] {
            assert!(!canonical_name(name), "{name}");
        }
    }

    #[test]
    fn cli_results_are_read_and_never_guessed() {
        assert_eq!(
            read_result(r#"{"transport_version":1,"ok":true,"kind":"compose"}"#),
            CliCheck::Valid
        );
        let problems = read_result(
            r#"{"ok":false,"diagnostics":[{"document":"x","code":"E","pointer":"/services/api/image","line":5,"column":3,"message":"Use an image reference."}]}"#,
        );
        let CliCheck::Problems(issues) = problems else {
            panic!("expected problems");
        };
        assert_eq!(issues[0].path, Some(JsonPath::parse("/services/api/image")));
        assert_eq!(issues[0].line, Some(5));
        let failure = read_result(
            r#"{"transport_version":1,"ok":false,"error":{"code":"E_CONFIG_INVALID","message":"Expected valid JSON."}}"#,
        );
        assert!(
            matches!(failure, CliCheck::Problems(issues) if issues[0].message == "Expected valid JSON.")
        );
        assert!(matches!(read_result("not json"), CliCheck::Unavailable(_)));
        assert!(matches!(read_result(""), CliCheck::Unavailable(_)));
    }
}
