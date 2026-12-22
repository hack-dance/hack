//! Collect Git metadata without refreshing the contributor's index or
//! inheriting a caller's alternate worktree or Git directory.
use crate::{output::display, worktree};
use serde::Serialize;
use std::{
    io::{self, Write},
    path::Path,
    sync::atomic::AtomicUsize,
};

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Git {
    is_repo: bool,
    head: Option<String>,
    branch: Option<String>,
    detached: Option<bool>,
    dirty: Option<bool>,
    local_branch_count: Option<usize>,
    worktrees: Option<Vec<Tree>>,
    error: Option<&'static str>,
}

#[derive(Serialize)]
struct Tree {
    path: String,
    head: Option<String>,
    branch: Option<String>,
    detached: bool,
}
fn trees(text: &str) -> Vec<Tree> {
    text.split("\n\n")
        .filter_map(|block| {
            let field = |label: &str| {
                block
                    .lines()
                    .find_map(|line| line.strip_prefix(label))
                    .map(str::trim)
            };
            let path = field("worktree ")?;
            let branch =
                field("branch ").map(|b| b.strip_prefix("refs/heads/").unwrap_or(b).to_owned());
            Some(Tree {
                path: path.into(),
                head: field("HEAD ").map(String::from),
                branch,
                detached: block.lines().any(|line| line == "detached"),
            })
        })
        .collect()
}

impl Git {
    pub fn read(root: &Path, signal: &AtomicUsize) -> Self {
        let git = |args: &[&str]| worktree::git(root, args, signal);
        if git(&["rev-parse", "--is-inside-work-tree"]).is_none_or(|s| s.trim() != "true") {
            return Self::default();
        }
        let head = git(&["rev-parse", "HEAD"]).map(|s| s.trim().to_string());
        let branch = git(&["branch", "--show-current"]).map(|s| s.trim().to_string());
        let dirty = git(&["-c", "core.fsmonitor=false", "status", "--porcelain"])
            .map(|s| !s.trim().is_empty());
        let local_branch_count = git(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])
            .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count());
        let worktrees = git(&["worktree", "list", "--porcelain"]).map(|s| trees(&s));
        let error =
            (head.is_none() || branch.is_none() || dirty.is_none() || local_branch_count.is_none())
                .then_some("git_command_failed");
        let branch = branch.filter(|s| !s.is_empty());
        Self {
            is_repo: true,
            head,
            detached: Some(branch.is_none()),
            branch,
            dirty,
            local_branch_count,
            worktrees,
            error,
        }
    }
    pub fn render(&self, out: &mut dyn Write, color: bool) -> io::Result<()> {
        let mut fields = vec![("Git repo", super::yes(self.is_repo))];
        if let Some(branch) = &self.branch {
            fields.push(("Branch", branch));
        }
        if let Some(head) = &self.head {
            fields.push(("HEAD", head.get(..12).unwrap_or(head)));
        }
        if let Some(dirty) = self.dirty {
            fields.push(("Dirty", super::yes(dirty)));
        }
        let count;
        if let Some(n) = self.local_branch_count {
            count = n.to_string();
            fields.push(("Local branches", &count));
        }
        let copies;
        if let Some(items) = &self.worktrees {
            copies = items.len().to_string();
            fields.push(("Worktrees", &copies));
        }
        if let Some(error) = self.error {
            fields.push(("Git error", error));
        }
        display::write_kv(&mut *out, "", &fields)?;
        if let Some(items) = self.worktrees.as_ref().filter(|v| !v.is_empty()) {
            writeln!(out, "\nGit worktrees")?;
            let rows = items
                .iter()
                .map(|t| {
                    [
                        t.path.as_str(),
                        t.branch.as_deref().unwrap_or(""),
                        if t.detached { "yes" } else { "" },
                    ]
                })
                .collect::<Vec<_>>();
            display::write_table(out, ["Path", "Branch", "Detached"], &rows, color)?;
        }
        Ok(())
    }
}
