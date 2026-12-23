//! Exact-root Git selection. Never inherit GIT_DIR, repository-local
//! redirection from the caller, credential helpers or a global Git config.
//! A directory without a .git marker is a standalone project. A broken
//! marker must never be interpreted as a standalone project.
use crate::{process::Task, project, settings};
use std::{
    env, fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicUsize,
    time::Duration,
};

pub(crate) fn inspection(root: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear()
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("-C")
        .arg(root)
        .args(args);
    for key in [
        "PATH",
        "HOME",
        "SYSTEMROOT",
        "TMPDIR",
        "TMP",
        "TEMP",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
    ] {
        if let Some(v) = env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd
}

/// A local write must have positive evidence of an untracked destination
/// in every repository, including a project nested below the Git root.
pub(crate) fn untracked(root: &Path, path: &Path, signal: &AtomicUsize) -> Option<()> {
    let Some(repo) = repository(root, signal)? else {
        return Some(());
    };
    let relative = path.strip_prefix(&repo.root).ok()?.to_str()?;
    let found = git(
        &repo.root,
        &[
            "-c",
            "core.fsmonitor=false",
            "ls-files",
            "--cached",
            "-z",
            "--",
            // APFS can resolve a differently cased tracked name to the
            // same destination even when the index has no exact match.
            &format!(":(icase,literal){relative}"),
        ],
        signal,
    )?;
    (found.is_empty() && repo.unchanged(signal)).then_some(())
}

pub(crate) fn ignored(root: &Path, path: &Path, signal: &AtomicUsize) -> Option<bool> {
    let name = path.strip_prefix(root).ok()?.to_str()?;
    let mut cmd = inspection(root, &["check-ignore", "-q", "--no-index", "--", name]);
    let reply = Task::capture(&mut cmd, &[], signal, Duration::from_secs(5)).ok()?;
    match reply.status.code()? {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

pub(crate) fn git(root: &Path, args: &[&str], signal: &AtomicUsize) -> Option<String> {
    let mut cmd = inspection(root, args);
    let bytes = Task::inspect(&mut cmd, signal, Duration::from_secs(10))?;
    (bytes.len() <= 1024 * 1024).then_some(())?;
    String::from_utf8(bytes).ok()
}

#[derive(PartialEq, Eq)]
struct Identity {
    admin: PathBuf,
    common: PathBuf,
    marker: Marker,
    dirs: [(u64, u64); 2],
}

fn directory(path: &Path) -> Option<(u64, u64)> {
    let m = fs::symlink_metadata(path).ok()?;
    m.is_dir().then_some((m.dev(), m.ino()))
}

#[derive(PartialEq, Eq)]
enum Marker {
    File(u64, u64, i64, i64),
    Directory(u64, u64, Option<(u64, u64, i64, i64)>),
}

// A Git file can be retargeted in place. For a directory, check its
// identity and the index directly. Creating a cooperative lock or a
// shared key in .git changes the directory ctime in every checkout.
fn marker(root: &Path) -> Option<Marker> {
    let path = root.join(".git");
    let m = path.symlink_metadata().ok()?;
    if m.is_file() {
        return Some(Marker::File(m.dev(), m.ino(), m.ctime(), m.ctime_nsec()));
    }
    if !m.is_dir() {
        return None;
    }
    let index = match path.join("index").symlink_metadata() {
        Ok(entry) if entry.is_file() => {
            Some((entry.dev(), entry.ino(), entry.ctime(), entry.ctime_nsec()))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        _ => return None,
    };
    Some(Marker::Directory(m.dev(), m.ino(), index))
}

fn identity(root: &Path, signal: &AtomicUsize) -> Option<Identity> {
    let before = marker(root)?;
    let data = git(
        root,
        &[
            "rev-parse",
            "--show-toplevel",
            "--absolute-git-dir",
            "--path-format=absolute",
            "--git-common-dir",
        ],
        signal,
    )?;
    let mut lines = data.lines();
    let mut next = || {
        let path = Path::new(lines.next()?);
        path.is_absolute().then_some(())?;
        path.canonicalize().ok()
    };
    if next()? != root {
        return None;
    }
    let admin = next()?;
    let common = next()?;
    if lines.next().is_some() || marker(root)? != before {
        return None;
    }
    Some(Identity {
        dirs: [directory(&admin)?, directory(&common)?],
        admin,
        common,
        marker: before,
    })
}

/// Git resolves a branch against the nearest enclosing repository. Keep the
/// project root for Compose paths, even when the checkout is a monorepo.
pub fn enclosing(root: &Path) -> Option<Option<&Path>> {
    for dir in root.ancestors() {
        let marker = dir.join(".git");
        if crate::inputs::absent(&marker) {
            continue;
        }
        let meta = marker.symlink_metadata().ok()?;
        if meta.is_dir() && crate::inputs::absent(&marker.join("commondir")) {
            return Some(None);
        }
        return meta.is_file().then_some(Some(dir));
    }
    Some(None)
}

/// A generated file may change Git's local ignore rules. A linked copy
/// uses its own project prefix and the verified primary's common info dir.
pub(crate) struct Repository {
    pub root: PathBuf,
    id: Identity,
}

impl Repository {
    pub(crate) fn admin(&self) -> &Path {
        &self.id.admin
    }

    /// Repeat the filesystem portion of an earlier Git check while a
    /// registry lock is held. No external program runs in this section.
    pub(crate) fn still_bound(&self) -> bool {
        marker(&self.root).as_ref() == Some(&self.id.marker)
            && directory(&self.id.admin) == Some(self.id.dirs[0])
            && directory(&self.id.common) == Some(self.id.dirs[1])
    }

    pub fn common(&self) -> &Path {
        &self.id.common
    }

    pub fn unchanged(&self, signal: &AtomicUsize) -> bool {
        identity(&self.root, signal).is_some_and(|now| now == self.id)
    }
}

pub(crate) const DISCOVERY_OVERRIDES: [&str; 5] = [
    "GIT_DIR",
    "GIT_COMMON_DIR",
    "GIT_WORK_TREE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
];

pub(crate) fn repository(root: &Path, signal: &AtomicUsize) -> Option<Option<Repository>> {
    if DISCOVERY_OVERRIDES
        .iter()
        .any(|key| env::var_os(key).is_some())
    {
        return None;
    }
    selected_repository(root, signal)
}

/// Resolve only the selected checkout. Every Git probe uses inspection(),
/// including linked worktree and common directory validation.
pub(crate) fn selected_repository(root: &Path, signal: &AtomicUsize) -> Option<Option<Repository>> {
    for parent in root.ancestors() {
        let git = parent.join(".git");
        if !crate::inputs::absent(&git) {
            let id = identity(parent, signal)?;
            if id.common != git || id.admin != git {
                let checkout = linked(parent, signal)??;
                if parent != root || checkout.here != id || !checkout.unchanged(parent, signal) {
                    return None;
                }
            }
            return Some(Some(Repository {
                root: parent.into(),
                id,
            }));
        }
    }
    Some(None)
}

/// The legacy local filename can also name the tracked "local" overlay.
/// Ask only the selected checkout's index and reject an identity change.
pub fn tracked_local(root: &Path, signal: &AtomicUsize) -> Option<Option<bool>> {
    if crate::inputs::absent(&root.join(".git")) {
        return Some(None);
    }
    let before = identity(root, signal)?;
    let result = git(
        root,
        &[
            "-c",
            "core.fsmonitor=false",
            "ls-files",
            "--cached",
            "-z",
            "--",
            ".hack/hack.env.local.yaml",
        ],
        signal,
    )?;
    if identity(root, signal)? != before {
        return None;
    }
    match result.as_str() {
        "" => Some(Some(false)),
        ".hack/hack.env.local.yaml\0" => Some(Some(true)),
        _ => None,
    }
}

pub struct Checkout {
    pub primary: PathBuf,
    here: Identity,
    there: Identity,
    listing: String,
}

pub fn enabled() -> bool {
    !matches!(env::var("CI").as_deref(), Ok("1" | "true"))
        && !matches!(
            settings::var("HACK_EXECUTION_MODE")
                .unwrap_or_default()
                .to_ascii_lowercase()
                .as_str(),
            "slim" | "codex"
        )
}

const LIST: &[&str] = &["worktree", "list", "--porcelain", "-z"];

/// The outer Option distinguishes an unverified checkout from a verified
/// checkout with no primary. Only the latter can use checkout-local inputs alone.
pub fn linked(root: &Path, signal: &AtomicUsize) -> Option<Option<Checkout>> {
    match root.join(".git").symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(None),
        Err(_) => return None,
        Ok(_) => {}
    }
    let here = identity(root, signal)?;
    if here.admin == here.common {
        return Some(None);
    }
    if here.common.file_name()? != ".git" || here.admin.parent()? != here.common.join("worktrees") {
        return None;
    }
    let primary = here.common.parent()?.to_owned();
    let there = identity(&primary, signal)?;
    if there.admin != here.common || there.common != here.common {
        return None;
    }
    let listing = git(root, LIST, signal)?;
    for path in [root, &primary] {
        let entry = format!("worktree {}", path.to_str()?);
        if listing.split('\0').filter(|field| *field == entry).count() != 1 {
            return None;
        }
    }
    Some(Some(Checkout {
        primary,
        here,
        there,
        listing,
    }))
}

impl Checkout {
    pub fn unchanged(&self, root: &Path, signal: &AtomicUsize) -> bool {
        identity(root, signal).is_some_and(|x| self.here == x)
            && identity(&self.primary, signal).is_some_and(|x| self.there == x)
            && git(root, LIST, signal).as_ref() == Some(&self.listing)
    }

    /// Only return a name whose normalized DNS label is unambiguous. The
    /// collision resolver owns names that require a disambiguating suffix.
    pub fn branch(&self, root: &Path, signal: &AtomicUsize) -> Option<String> {
        let read = || git(root, &["symbolic-ref", "--quiet", "HEAD"], signal);
        let reference = read()?;
        let branch = reference.strip_suffix('\n')?.strip_prefix("refs/heads/")?;
        let slug = branch_slug(&self.listing, root.to_str()?, branch)?;
        (self.unchanged(root, signal) && read()? == reference).then_some(slug)
    }
}

/// Resolve an explicit instance to a real linked checkout only when the
/// listing, common Git directory and branch identity agree.
pub(crate) fn named(root: &Path, requested: &str, signal: &AtomicUsize) -> Option<Option<PathBuf>> {
    if crate::inputs::absent(&root.join(".git")) {
        return Some(None);
    }
    let repo = root;
    let here = identity(repo, signal)?;
    let listing = git(repo, LIST, signal)?;
    let mut result = None;
    for entry in listing.split("\0\0").skip(1).filter(|s| !s.is_empty()) {
        let mut fields = entry.split('\0');
        let candidate = fields.next()?.strip_prefix("worktree ")?;
        let Some(branch) = fields.find_map(|s| s.strip_prefix("branch refs/heads/")) else {
            continue;
        };
        if branch != requested && project::slug(branch).as_deref() != Some(requested) {
            continue;
        }
        let name = branch_slug(&listing, candidate, branch)?;
        let path = Path::new(candidate);
        let linked = linked(path, signal)??;
        if result.is_some()
            || linked.here.common != here.common
            || linked.listing != listing
            || linked.branch(path, signal)? != name
        {
            return None;
        }
        result = Some(path.to_owned());
    }
    (identity(repo, signal)? == here && git(repo, LIST, signal)? == listing).then_some(result)
}

fn branch_slug(listing: &str, root: &str, branch: &str) -> Option<String> {
    let mut found = false;
    let mut seen = std::collections::BTreeMap::new();
    for entry in listing.split("\0\0").filter(|s| !s.is_empty()) {
        let mut roots = entry
            .split('\0')
            .filter_map(|field| field.strip_prefix("worktree "));
        let path = roots.next()?;
        let mut refs = entry
            .split('\0')
            .filter_map(|field| field.strip_prefix("branch refs/heads/"));
        let name = refs.next();
        if roots.next().is_some() || refs.next().is_some() {
            return None;
        }
        if path == root {
            if found || name != Some(branch) {
                return None;
            }
            found = true;
        }
        if let Some(name) = name {
            if !name.is_ascii() {
                return None;
            }
            let key = project::slug(name)?;
            if let Some(other) = seen.insert(key, name)
                && name != other
            {
                return None;
            }
        }
    }
    let slug = project::slug(branch)?;
    (found && slug.len() <= 63).then_some(slug)
}

/// Consult only this checkout's index, without inherited Git variables,
/// pathspec expansion, or a configured file-system monitor.
pub fn tracked(root: &Path, paths: &[&str], signal: &AtomicUsize) -> bool {
    let mut args = vec![
        "--literal-pathspecs",
        "-c",
        "core.fsmonitor=false",
        "ls-files",
        "-z",
        "--cached",
        "--",
    ];
    args.extend_from_slice(paths);
    git(root, &args, signal).is_some_and(|listing| {
        let tracked = listing
            .split_terminator('\0')
            .collect::<std::collections::HashSet<_>>();
        paths.iter().all(|p| tracked.contains(p))
    })
}

/// Local metadata for a read-only target reference, never authority for
/// a mutation. Nested projects use the enclosing repository's identity.
pub struct Observation {
    pub kind: &'static str,
    pub git_branch: Option<String>,
    pub automatic: Option<String>,
}

pub fn observe(root: &Path, auto: bool, signal: &AtomicUsize) -> Option<Observation> {
    let nearest = || {
        root.ancestors()
            .find(|dir| !crate::inputs::absent(&dir.join(".git")))
    };
    let Some(repo) = nearest() else {
        return Some(Observation {
            kind: "not_git",
            git_branch: None,
            automatic: None,
        });
    };
    let check = identity(repo, signal)?;
    let linked = check.admin != check.common;
    let raw = git(repo, &["branch", "--show-current"], signal)?;
    let name = settings::trim(&raw);
    if name.chars().any(char::is_control) {
        return None;
    }
    let automatic = if linked && auto && !name.is_empty() {
        let listing = git(repo, LIST, signal)?;
        Some(branch_slug(&listing, repo.to_str()?, name)?)
    } else {
        None
    };
    if nearest()? != repo
        || marker(repo)? != check.marker
        || directory(&check.admin)? != check.dirs[0]
        || directory(&check.common)? != check.dirs[1]
    {
        return None;
    }
    Some(Observation {
        kind: if linked { "linked" } else { "primary" },
        git_branch: (!name.is_empty()).then(|| name.to_owned()),
        automatic,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_select_verified_noncolliding_worktree_names() {
        let listing =
            "worktree /a\0branch refs/heads/main\0\0worktree /b\0branch refs/heads/my/topic\0\0";
        assert_eq!(
            branch_slug(listing, "/b", "my/topic").as_deref(),
            Some("my-topic")
        );
        assert_eq!(branch_slug(listing, "/a", "my/topic"), None);
        assert_eq!(branch_slug(listing, "/c", "my/topic"), None);
        assert_eq!(
            branch_slug(&listing.replace("/main", "/my-topic"), "/b", "my/topic"),
            None
        );
        assert_eq!(
            branch_slug(
                &listing.replace("branch refs/heads/my/topic", "detached"),
                "/b",
                "my/topic"
            ),
            None
        );
    }
}
