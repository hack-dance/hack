//! Find all surrounding checkouts without running repository-controlled Git
//! config, hooks, aliases, credential helpers or relative PATH entries.
use crate::settings;
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

fn file(path: &Path, max: usize) -> Option<Option<String>> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Some(None),
        Ok(m) if m.is_file() => Some(Some(
            String::from_utf8(settings::read_regular(path, max).ok()?).ok()?,
        )),
        _ => None,
    }
}
fn pointer(path: &Path) -> Option<Option<String>> {
    let mut data = file(path, 16 * 1024)?;
    if let Some(s) = &mut data {
        if s.ends_with('\n') {
            s.pop();
        }
        if s.is_empty() || s.chars().any(char::is_control) {
            return None;
        }
    }
    Some(data)
}

#[derive(Default)]
struct Core {
    worktrees: Vec<String>,
    bare: bool,
    per_tree: bool,
}
fn flag(input: Option<&str>) -> Option<bool> {
    match input.unwrap_or("true").to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" | "" => Some(false),
        _ => None,
    }
}
impl Core {
    fn read(dir: &Path, linked: bool) -> Option<Self> {
        let mut core = Self::default();
        if !linked {
            core.parse(&file(&dir.join("config"), 1024 * 1024)??, false)?;
        }
        if let Some(text) = file(&dir.join("config.worktree"), 1024 * 1024)? {
            core.parse(&text, true)?;
        }
        Some(core)
    }
    fn parse(&mut self, text: &str, local: bool) -> Option<()> {
        let mut section = String::new();
        for line in text.lines().map(settings::trim) {
            if line.is_empty() || line.starts_with(['#', ';']) {
                continue;
            }
            if line.ends_with('\\') {
                return None;
            }
            if let Some(header) = line.strip_prefix('[') {
                let header = header.strip_suffix(']')?.trim();
                let (group, suffix) = header
                    .split_once(char::is_whitespace)
                    .unwrap_or((header, ""));
                section = group.to_ascii_lowercase();
                if section.is_empty()
                    || section.starts_with("include")
                    || !section
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
                {
                    return None;
                }
                if !suffix.is_empty() {
                    let sub = suffix.trim().strip_prefix('"')?.strip_suffix('"')?;
                    if sub.contains('"') {
                        return None;
                    }
                    section.clear();
                }
                continue;
            }
            if section.is_empty() {
                continue;
            }
            let (key, value) = line.split_once('=').map_or((line, None), |(key, value)| {
                (settings::trim(key), Some(settings::trim(value)))
            });
            match (section.as_str(), key.to_ascii_lowercase().as_str()) {
                ("core", "worktree") => {
                    let path = value?;
                    if path.is_empty() || path.contains(['"', '\\', '#', ';']) {
                        return None;
                    }
                    self.worktrees.push(path.to_owned());
                }
                ("core", "bare") if !local || self.per_tree => self.bare = flag(value)?,
                ("extensions", "worktreeconfig") if !local => self.per_tree = flag(value)?,
                _ => (),
            }
        }
        Some(())
    }
}

fn add(roots: &mut BTreeSet<PathBuf>, path: &Path) -> Option<()> {
    let path = settings::absolute(path)?;
    match path.canonicalize() {
        Ok(real) => {
            roots.insert(real);
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        _ => return None,
    }
    roots.insert(path);
    Some(())
}
fn family(dir: &Path, roots: &mut BTreeSet<PathBuf>) -> Option<()> {
    let entry = dir.join(".git");
    let git = match entry.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(()),
        Ok(m) if m.is_file() => {
            settings::absolute(&dir.join(pointer(&entry)??.strip_prefix("gitdir: ")?))?
        }
        Ok(m) if m.is_dir() || m.is_symlink() => entry,
        _ => return None,
    };
    if !git.is_dir() {
        return None;
    }
    add(roots, dir)?;
    let pointer_to_common = pointer(&git.join("commondir"))?;
    let common = settings::absolute(&git.join(pointer_to_common.as_deref().unwrap_or(".")))?;
    if !common.is_dir() {
        return None;
    }
    let canonical = common.canonicalize().ok()?;
    let core = Core::read(&canonical, false)?;
    let mut main = false;
    for path in [&common, &canonical] {
        if path.file_name()? == ".git" {
            main = true;
            add(roots, path.parent()?)?;
        }
        for checkout in &core.worktrees {
            main = true;
            add(roots, &path.join(checkout))?;
        }
    }
    if !main && pointer_to_common.is_some() && !core.bare {
        return None;
    }
    let registry = canonical.join("worktrees");
    let entries = match fs::read_dir(&registry) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(()),
        Err(_) => return None,
    };
    for entry in entries {
        let dir = entry.ok()?.path();
        let link = pointer(&dir.join("gitdir"))??;
        add(roots, settings::absolute(&dir.join(link))?.parent()?)?;
        for path in Core::read(&dir, true)?.worktrees {
            add(roots, &dir.join(path))?;
        }
    }
    Some(())
}

pub(super) fn forbidden(project: &Path) -> Option<BTreeSet<PathBuf>> {
    let mut roots = BTreeSet::new();
    add(&mut roots, project)?;
    for dir in project.canonicalize().ok()?.ancestors() {
        family(dir, &mut roots)?;
    }
    Some(roots)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn worktree_locations_must_be_unambiguous() {
        let mut core = Core::default();
        core.parse(
            "[core]\nworktree = ../render tree\nbare = false\n[extensions]\nworktreeConfig\n",
            false,
        )
        .unwrap();
        core.parse("[core]\nworktree = /other\nbare = yes", true)
            .unwrap();
        assert!(core.bare);
        assert_eq!(core.worktrees, ["../render tree", "/other"]);
        for line in [
            "[IncludeIf \"gitdir:some\"]",
            "[core]\nworktree = \"here\"",
            "[core]\nbare = sometimes",
            "[core]\nworktree = \\",
        ] {
            assert!(Core::default().parse(line, false).is_none());
        }
    }
}
