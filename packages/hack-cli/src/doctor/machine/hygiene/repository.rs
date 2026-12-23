//! Query Git only for the work tree containing the configured store
//! or key. Never search for a project from the caller's working directory.
use super::*;
use crate::worktree;

fn locate(path: &Path, signal: &AtomicUsize) -> Option<Option<(PathBuf, PathBuf)>> {
    let mut dir = path.parent()?;
    let base = loop {
        match dir.canonicalize() {
            Ok(dir) => break dir,
            Err(e) if e.kind() == io::ErrorKind::NotFound => dir = dir.parent()?,
            _ => return None,
        }
    };
    if !base
        .ancestors()
        .any(|dir| !inputs::absent(&dir.join(".git")))
    {
        return Some(None);
    }
    let kind = worktree::git(
        &base,
        &["rev-parse", "--is-inside-work-tree", "--is-inside-git-dir"],
        signal,
    )?;
    if kind.trim() == "false\ntrue" {
        return Some(None);
    }
    if kind.lines().next() != Some("true") {
        return None;
    }
    let top = worktree::git(&base, &["rev-parse", "--show-toplevel"], signal)?;
    let root = Path::new(top.trim_end_matches('\n')).canonicalize().ok()?;
    let target = if path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        path.canonicalize().ok()?
    } else {
        base.join(path.strip_prefix(dir).ok()?)
    };
    if target == root || !target.starts_with(&root) {
        return Some(None);
    }
    Some(Some((root, target)))
}

fn pattern(name: &str) -> String {
    let mut entry = String::new();
    for part in name.split('/') {
        entry.push('/');
        for (i, c) in part.char_indices() {
            if matches!(c, '*' | '?' | '[' | ']' | '\\')
                || i == 0 && matches!(c, '!' | '#')
                || c == ' ' && i + 1 == part.len()
            {
                entry.push('\\')
            }
            entry.push(c);
        }
    }
    entry
}

pub(super) fn inspect(findings: &mut Findings, path: &Path, holds: &str, signal: &AtomicUsize) {
    let name = shown(path);
    let (root, target) = match locate(path, signal) {
        Some(None) => return,
        Some(Some(pair)) => pair,
        None => {
            findings.error(format!("{name} holds {holds} inside a git checkout, but git could not name its work tree to check whether it tracks or ignores it; make git work there, or move it out of the checkout."));
            return;
        }
    };
    let rel = target
        .strip_prefix(&root)
        .expect("contained store path")
        .to_string_lossy();
    let tracked = worktree::git(
        &root,
        &[
            "-c",
            "core.fsmonitor=false",
            "--literal-pathspecs",
            "ls-files",
            "--cached",
            "-z",
            "--",
            &rel,
        ],
        signal,
    );
    if !tracked.is_some_and(|s| s.is_empty()) {
        let advice = if safe_text(&rel) == rel {
            format!(
                "untrack it with git --literal-pathspecs rm --cached -- '{}' (from the project root)",
                rel.replace('\'', "'\\''")
            )
        } else {
            "untrack it with git rm --cached (its name holds control characters, so no command is printed)".to_owned()
        };
        if holds == STORE {
            findings.messages.push(format!("git tracks {name} (or cannot say whether it does), an encrypted secret store: anyone with the repository has its ciphertext, so keep its key out of git; to stop sharing it, {advice}."));
        } else {
            findings.error(format!("git tracks {name} (or cannot say whether it does), and it holds {holds}: {advice}, then treat what it held as exposed."));
        }
    } else if worktree::ignored(&root, &target, signal) == Some(false) {
        let entry = pattern(&rel);
        if entry.chars().any(|c| c.is_ascii_control()) || entry.ends_with(' ') {
            findings.messages.push(format!("git does not ignore {name}, which holds {holds}; its name has a line break, a control character or a trailing space, so add an ignore entry for it to .gitignore by hand."));
        } else {
            findings.messages.push(format!("{name} holds {holds} inside the git work tree at {}, which does not ignore it; add '{}' to {} by hand, or move it out of that tree.",shown(&root),safe_text(&entry),shown(&root.join(".gitignore"))));
        }
    }
}
