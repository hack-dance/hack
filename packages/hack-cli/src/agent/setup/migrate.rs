//! Plan migrations without changing configuration. Only recognized Hack
//! renders with a replacement are eligible for a backed-up removal.
mod backup;
mod plugin;
mod report;
use super::{Status, codex, home, invalid, ownership, project_root};
use crate::{
    agent::CONTENT,
    cli::Invocation,
    inputs, output,
    process::{self, QuitSignals},
    settings,
};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    Project,
    Global,
}

struct Target {
    id: &'static str,
    label: &'static str,
    client: &'static str,
    path: &'static str,
}

const TARGETS: [Target; 5] = [
    Target {
        id: "cursor-rules",
        label: "Cursor rules",
        client: "cursor",
        path: ".cursor/rules/hack.mdc",
    },
    Target {
        id: "claude-hack-init-skill",
        label: "Claude hack-init skill",
        client: "claude",
        path: ".claude/skills/hack-init/SKILL.md",
    },
    Target {
        id: "codex-hack-cli-skill",
        label: "Codex hack-cli skill",
        client: "codex",
        path: ".codex/skills/hack-cli/SKILL.md",
    },
    Target {
        id: "codex-hack-init-skill",
        label: "Codex hack-init skill",
        client: "codex",
        path: ".codex/skills/hack-init/SKILL.md",
    },
    Target {
        id: "shared-hack-cli-skill",
        label: "Shared Hack skill",
        client: "shared",
        path: ".ai/skills/hack-cli/SKILL.md",
    },
];

impl Target {
    fn applies(&self, scope: Scope, clients: &[&str]) -> bool {
        if self.client == "shared" {
            scope == Scope::Global && clients.iter().any(|c| *c == "codex" || *c == "claude")
        } else {
            clients.contains(&self.client)
        }
    }

    fn owned(&self, text: &str) -> bool {
        let history = &CONTENT.skills;
        if self.client == "cursor" {
            ownership::owned(
                text,
                include_str!("../../../../../.cursor/rules/hack.mdc"),
                &history.cursor,
            )
        } else if self.path.contains("hack-init") {
            ownership::owned(text, codex::INIT, &history.init)
        } else {
            ownership::owned(text, codex::CLI, &history.cli)
        }
    }

    fn marked(&self, text: &str) -> bool {
        if self.client == "cursor" {
            text.contains("# BEGIN HACK INTEGRATION") && text.contains("# END HACK INTEGRATION")
        } else {
            ownership::marker(
                text,
                if self.path.contains("hack-init") {
                    "hack-init"
                } else {
                    "hack-cli"
                },
            )
        }
    }
}

#[derive(Serialize)]
struct Check {
    scope: Scope,
    client: &'static str,
    status: &'static str,
    message: &'static str,
}

#[derive(Serialize)]
struct Entry {
    scope: Scope,
    target: &'static str,
    replacement: &'static str,
    path: PathBuf,
    action: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip)]
    spec: &'static Target,
    #[serde(skip)]
    root: PathBuf,
}

const LINK: &str = "Hack left this path unchanged because it is reached through a symbolic link, which rollback could not recreate. Remove it yourself if the plugin replaces it.";

impl Entry {
    fn preserve(&mut self, reason: &'static str) {
        self.action = "preserve";
        self.reason = Some(reason);
        self.message=Some(match reason{
            "no-plugin-replacement"=>"Hack preserved Cursor rules because the skills-only hack plugin ships no replacement rules. Review any legacy rule cleanup separately; --skip-plugin-check does not authorize removal.".into(),
            "symlinked-path"=>LINK.into(),
            other=>{
                let cause=match other{
                    "customized-content"=>"it was edited after Hack wrote it or does not match a known Hack render",
                    "missing-ownership-marker"=>"it has no Hack ownership marker",
                    "not-a-regular-file"=>"it is not a regular file",
                    _=>"it could not be read",
                };
                format!("Hack left this path unchanged because {cause}. Delete it yourself if it is no longer needed.")
            }
        });
    }

    fn inspect(&mut self, replaced: bool) {
        let path = &self.path;
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            Err(_) => return self.preserve("unreadable"),
        };
        if meta.is_symlink() || path.canonicalize().is_ok_and(|p| p != *path) {
            return self.preserve("symlinked-path");
        }
        if !meta.is_file() {
            return self.preserve("not-a-regular-file");
        }
        let Ok(bytes) = settings::read_regular(path, 1024 * 1024) else {
            return self.preserve("unreadable");
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return self.preserve("unreadable");
        };
        if !self.spec.owned(text) {
            return self.preserve(if self.spec.marked(text) {
                "customized-content"
            } else {
                "missing-ownership-marker"
            });
        }
        if self.replacement == "cursor" {
            return self.preserve("no-plugin-replacement");
        }
        if replaced {
            self.action = "remove";
        } else {
            self.action = "blocked";
            self.message = Some(
                "Hack-owned, but the replacement plugin is not verified; apply would refuse."
                    .into(),
            );
        }
    }
}

#[derive(Default)]
struct Plan {
    checks: Vec<Check>,
    entries: Vec<Entry>,
}

impl Plan {
    fn scope(
        &mut self,
        scope: Scope,
        root: Option<&Path>,
        home: Option<&Path>,
        clients: &[&'static str],
        skip: &[&str],
    ) {
        if let (Some(root), Some(home)) = (root, home) {
            for &client in clients {
                let status = if skip.contains(&client) {
                    "skipped"
                } else {
                    plugin::check(client, scope, root, home)
                };
                self.checks.push(Check {
                    scope,
                    client,
                    status,
                    message: plugin::message(status),
                });
            }
        }
        for spec in TARGETS.iter().filter(|t| t.applies(scope, clients)) {
            let mut item = Entry {
                scope,
                target: spec.id,
                replacement: spec.client,
                path: PathBuf::new(),
                action: "absent",
                reason: None,
                message: None,
                spec,
                root: root.unwrap_or(Path::new("")).into(),
            };
            if let Some(root) = root
                && home.is_some()
            {
                let replaced = self.checks.iter().any(|c| {
                    c.scope == scope
                        && (spec.client == c.client
                            || spec.client == "shared" && c.client != "cursor")
                        && matches!(c.status, "skipped" | "verified")
                });
                item.path = root.join(spec.path);
                item.inspect(replaced);
            } else {
                item.action = "error";
                item.message = Some(
                    if home.is_none() {
                        "HOME is not set; cannot resolve integration paths."
                    } else {
                        "Project root could not be resolved."
                    }
                    .into(),
                );
            }
            self.entries.push(item);
        }
    }
}

fn run(cmd: &Invocation, signal: &std::sync::atomic::AtomicUsize) -> Status {
    let usage = |msg| output::usage(cmd.flag("json"), &cmd.path, msg);
    if let Some(raw) = cmd.value("rollback-manifest") {
        let path = settings::trim(raw);
        if path.is_empty() {
            return usage("--rollback-manifest needs a manifest path.");
        }
        if !cmd.only(&["rollback-manifest", "json", "no-interactive"]) {
            return usage(
                "--rollback-manifest takes only the manifest path (and --json); the manifest records the scopes and files.",
            );
        }
        return backup::rollback(cmd, Path::new(path), signal);
    }
    let mut skip = Vec::new();
    if let Some(value) = cmd.value("skip-plugin-check") {
        for client in value
            .split(',')
            .map(settings::trim)
            .filter(|s| !s.is_empty())
        {
            if client == "all" {
                skip.extend(plugin::CLIENTS)
            } else if plugin::CLIENTS.contains(&client) {
                skip.push(client)
            } else {
                return usage("--skip-plugin-check accepts only claude, codex, cursor or all.");
            }
        }
        if skip.is_empty() {
            return usage("--skip-plugin-check needs claude, codex, cursor or all.");
        }
    }
    let mut clients = plugin::CLIENTS
        .into_iter()
        .filter(|c| cmd.flag(c))
        .collect::<Vec<_>>();
    if clients.is_empty() {
        clients.extend(plugin::CLIENTS)
    }
    let home = home().ok();
    let mut plan = Plan::default();
    if !cmd.flag("global") || cmd.flag("all-scopes") {
        let Some(root) = project_root(cmd)? else {
            return inputs::conflict(cmd.flag("json"));
        };
        plan.scope(
            Scope::Project,
            Some(&root),
            home.as_deref(),
            &clients,
            &skip,
        )
    }
    if cmd.flag("global") || cmd.flag("all-scopes") {
        plan.scope(
            Scope::Global,
            home.as_deref(),
            home.as_deref(),
            &clients,
            &skip,
        )
    }
    if cmd.flag("apply") {
        backup::apply(cmd, &plan, home.as_deref(), signal)
    } else {
        report::preview(cmd, &plan)
    }
}

pub(super) fn execute(cmd: &Invocation) -> Option<Status> {
    let signals = QuitSignals::listen().ok()?;
    let result = run(cmd, &signals.status);
    if let Some(code) = process::interrupted_exit(&signals.status) {
        return Some(Ok(code));
    }
    Some(match result {
        Ok(code) => Ok(code),
        Err(_) => output::failure(
            cmd.flag("json"),
            "E_CONFIG_INVALID",
            "Could not safely complete plugin migration. Check the selected paths and backup directory.",
        ),
    })
}

/// Reuse the exact ownership and plugin checks for upgrade previews and
/// application. The caller re-plans before moving an original to recovery.
pub(crate) struct MigrationFile {
    pub path: PathBuf,
    pub target: &'static str,
    pub blocked: bool,
}

pub(crate) fn upgrade_files(root: &Path, home: &Path, global: bool) -> Vec<MigrationFile> {
    let mut plan = Plan::default();
    let scope = if global {
        Scope::Global
    } else {
        Scope::Project
    };
    plan.scope(scope, Some(root), Some(home), &plugin::CLIENTS, &[]);
    plan.entries
        .into_iter()
        .filter(|entry| matches!(entry.action, "remove" | "blocked"))
        .map(|entry| MigrationFile {
            path: entry.path,
            target: entry.target,
            blocked: entry.action == "blocked",
        })
        .collect()
}
