//! Count tracked state and unignored dotenv overlays without changing
//! the index. An unreadable Git checkout is a failed inspection.
use crate::{private_files, worktree};
use std::{path::Path, sync::atomic::AtomicUsize};

pub(crate) struct Generated {
    pub key: bool,
    pub open: usize,
    pub shared: usize,
    pub files: usize,
}

pub(crate) fn generated_files(
    root: &Path,
    folder: &str,
    signal: &AtomicUsize,
) -> Option<Generated> {
    if !matches!(folder, ".hack" | ".dev") {
        return None;
    }
    let key = private_files::load().env_key;
    let patterns = [
        ".internal",
        ".branch",
        ".env",
        ".env.*",
        ".env.state.json",
        "tickets",
        "hack.env.*.local.yaml",
        ".hack.env*.tmp",
    ]
    .map(|s| format!("{folder}/{s}"));
    let mut args = vec!["ls-files", "-z", "--"];
    args.extend(patterns.iter().map(String::as_str));
    args.push(&key);
    let tracked = worktree::git(root, &args, signal)?;
    let other = worktree::git(
        root,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            &patterns[3],
        ],
        signal,
    )?;
    let prefix = format!("{folder}/.env.");
    let overlay = |path: &str| {
        path.strip_prefix(&prefix).is_some_and(|name| {
            !matches!(
                name,
                "state.json"
                    | "example"
                    | "sample"
                    | "template"
                    | "dist"
                    | "bak"
                    | "backup"
                    | "old"
                    | "orig"
            )
        })
    };
    let paths = tracked.split_terminator('\0').collect::<Vec<_>>();
    let state = format!("{folder}/.env.state.json");
    Some(Generated {
        key: paths.contains(&key.as_str()),
        open: other.split_terminator('\0').filter(|p| overlay(p)).count(),
        shared: paths.iter().filter(|p| overlay(p)).count(),
        files: paths
            .iter()
            .filter(|p| !p.starts_with(&prefix) || **p == state)
            .count(),
    })
}
