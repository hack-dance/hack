//! Turn diagnostic hints into a recovery checklist. Never run suggestions
//! or copy a shell command verbatim from a project's output.
use crate::output;
use serde::Serialize;
use serde_json::Value;
use std::path::Path;

#[derive(Serialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Guidance {
    temporary_breakage: Vec<&'static str>,
    configuration_repair: Vec<&'static str>,
    choices: Vec<String>,
    follow_up: Vec<String>,
    verify: [&'static str; 1],
    capture: [&'static str; 1],
}

fn add<T: PartialEq>(items: &mut Vec<T>, item: T) {
    if !items.contains(&item) {
        items.push(item)
    }
}

fn repairable(name: &str) -> bool {
    matches!(name, "caddy local ca" | "dns:hack" | "dns:hack.gy")
}

fn actionable(name: &str, message: &str) -> bool {
    !(name == "agent integrations"
        || message == "Not found (optional)"
        || message.starts_with("Skipped (")
        || (name == "project" && message.contains("run 'hack init' in a repo"))
        || (name == "gateway tokens" && message.contains("No active tokens")))
}

fn scope(command: &str, root: Option<&Path>) -> String {
    let Some(project) = root.and_then(Path::to_str) else {
        return command.into();
    };
    let name = if project
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"_./:-".contains(&c))
    {
        project.to_owned()
    } else {
        format!("'{}'", project.replace('\'', "'\"'\"'"))
    };
    match command {
        "hack doctor"
        | "hack doctor --fix"
        | "hack restart"
        | "hack down"
        | "hack env materialize"
        | "hack secrets retire-store" => format!("{command} --path {name}"),
        _ => command.replace("<repo>", &name),
    }
}

impl Guidance {
    pub fn new() -> Self {
        Self {
            temporary_breakage: Vec::new(),
            configuration_repair: Vec::new(),
            choices: Vec::new(),
            follow_up: Vec::new(),
            verify: ["hack doctor"],
            capture: ["hack crash-capture --path <repo>"],
        }
    }
    fn hints(&mut self, text: &str) -> bool {
        let mut found = false;
        for action in [
            "hack global up",
            "hack restart",
            "hack down",
            "hack projects prune",
        ] {
            if text.contains(action) {
                add(&mut self.temporary_breakage, action);
                found = true;
            }
        }
        if text.contains("hack daemon clear") {
            for action in ["hack daemon clear", "hack daemon start"] {
                add(&mut self.temporary_breakage, action)
            }
            found = true;
        } else if text.contains("hack daemon start") {
            add(&mut self.temporary_breakage, "hack daemon start");
            found = true;
        }
        for action in ["hack env materialize", "hack doctor --fix"] {
            if text.contains(action) {
                add(&mut self.configuration_repair, action);
                found = true;
            }
        }
        found
    }
    fn manual(&mut self, item: &str) {
        let (name, message) = item.split_once(": ").unwrap_or(("doctor follow-up", item));
        if !actionable(name, message) {
            return;
        }
        if name == "secret integrity" && message.contains("hack secrets retire-store") {
            add(&mut self.choices,"Restore the encrypted store key from its original file (mode 600) or set HACK_SECRETS_FILE_KEY to that key.".into());
            add(&mut self.choices,"If the key is permanently lost, `hack secrets retire-store` moves the store aside and prints how to restore it. Check other shells before confirming with --allow-unchecked.".into());
        } else if self.hints(message) {
            return;
        } else if message.contains("hack daemon restart") {
            add(&mut self.temporary_breakage, "hack daemon restart");
            return;
        } else if repairable(name) {
            add(&mut self.configuration_repair, "hack doctor --fix");
            return;
        }
        add(&mut self.follow_up, format!("{name}: {message}"));
    }
    /// A doctor row asks for one action: the first its message names. The
    /// captured logs above can list several.
    pub(crate) fn finding(&mut self, name: &str, message: &str) {
        if !actionable(name, message) {
            return;
        }
        for action in [
            "hack global up",
            "hack restart",
            "hack down",
            "hack projects prune",
            "hack env materialize",
            "hack daemon clear",
            "hack daemon restart",
            "hack daemon start",
        ] {
            if !message.contains(action) {
                continue;
            }
            if action == "hack env materialize" {
                add(&mut self.configuration_repair, action);
            } else {
                add(&mut self.temporary_breakage, action);
            }
            if action == "hack daemon clear" {
                add(&mut self.temporary_breakage, "hack daemon start");
            }
            return;
        }
        if message.contains("hack doctor --fix") || repairable(name) {
            add(&mut self.configuration_repair, "hack doctor --fix");
        } else {
            self.follow_up.push(format!("{name}: {message}"));
        }
    }
    pub fn observe(&mut self, name: &str, status: i32, out: &str, err: &str) {
        let global = name == "hack_global_status";
        if !global && name != "hack_doctor_project" && status == 0 {
            return;
        }
        let mut found = false;
        for text in [out, err] {
            found |= self.hints(text);
            for line in text
                .lines()
                .map(str::trim)
                .skip_while(|l| *l != "Manual follow-up:")
                .skip(1)
            {
                if line.is_empty() {
                    break;
                }
                if let Some(item) = line.strip_prefix("- ") {
                    self.manual(item);
                    found = true;
                } else if line.ends_with(':') {
                    break;
                }
            }
        }
        if global
            && let Ok(doc) = serde_json::from_str::<Value>(out)
            && doc["summary"].is_object()
            && doc["summary"]["ok"] != true
        {
            add(&mut self.temporary_breakage, "hack global up");
            found = true;
        }
        if found || status == 0 {
            return;
        }
        let title = match name {
            "hack_global_status" => "hack global status",
            "hack_daemon_status" => "hack daemon status",
            "hack_doctor_project" => "doctor",
            _ => return,
        };
        add(
            &mut self.follow_up,
            format!("{title}: Review {name}.log for detailed recovery guidance"),
        );
    }

    /// The JSON carries unscoped guidance and concrete next steps. The text
    /// groups those same steps by restart, repair, verification and capture.
    pub fn render(&self, root: Option<&Path>) -> (Vec<String>, String) {
        let (steps, lines) = self.workflow(root, true);
        (
            steps,
            lines
                .into_iter()
                .map(|s| output::label(&s))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    /// Doctor itself already classified the findings. None means that no
    /// finding needs an action.
    pub(crate) fn after_doctor(&self) -> Option<Vec<String>> {
        let idle = self.temporary_breakage.is_empty()
            && self.configuration_repair.is_empty()
            && self.choices.is_empty()
            && self.follow_up.is_empty();
        (!idle).then(|| self.workflow(None, false).1)
    }

    fn workflow(&self, root: Option<&Path>, classify: bool) -> (Vec<String>, Vec<String>) {
        let doctor = scope(self.verify[0], root);
        let mut steps = Vec::new();
        let mut lines = Vec::new();
        if classify {
            steps.push(format!(
                "Run `{doctor}` to classify restart versus repair work."
            ));
            lines.extend(["1. Classify:".to_owned(), format!("   - `{doctor}`")]);
        }
        let mut number = usize::from(classify);
        let mut group = |name: &str, items: Vec<String>| {
            if !items.is_empty() {
                number += 1;
                lines.push(format!("{number}. {name}:"));
                lines.extend(items.into_iter().map(|s| format!("   - {s}")));
            }
        };
        let commands = |items: &[&str]| {
            items
                .iter()
                .map(|cmd| format!("`{}`", scope(cmd, root)))
                .collect::<Vec<_>>()
        };
        for (title, kind, actions) in [
            ("Fix now", "Temporary breakage", &self.temporary_breakage),
            (
                "Repair configuration",
                "Configuration repair",
                &self.configuration_repair,
            ),
        ] {
            let items = commands(actions);
            steps.extend(items.iter().map(|s| format!("{kind}: {s}.")));
            group(title, items);
        }
        if !self.choices.is_empty() {
            let scoped = scope("hack secrets retire-store", root);
            let items = self
                .choices
                .iter()
                .map(|s| s.replace("hack secrets retire-store", &scoped))
                .collect::<Vec<_>>();
            steps.push(format!("Choose one: {}", items.join(" ")));
            group("Choose one", items);
        }
        for item in &self.follow_up {
            steps.push(format!("Manual follow-up: {item}"));
        }
        group("Investigate", self.follow_up.clone());
        steps.push(format!("Verify with `{doctor}`."));
        group("Verify", commands(&self.verify));
        let capture = commands(&self.capture);
        steps.push(format!(
            "If it still fails, run {} again after the next repro.",
            capture[0]
        ));
        group("If it still fails", capture);
        (steps, lines)
    }
}
