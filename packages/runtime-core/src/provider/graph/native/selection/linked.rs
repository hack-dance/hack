//! Verify the Git link selected by the frontend without starting Git in
//! the VM owner or following an arbitrary path supplied by a checkout.
//! Managed values stay with the frontend. Only local compiler input belongs here.
use super::{CandidateError, Document, Identity, directory, document, family, refused};
use std::path::{Component, Path, PathBuf};

#[derive(Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum DirectLocal {
    /// Includes older clients. Never guess a primary for a linked checkout.
    #[default]
    Unspecified,
    /// CI and non-inheriting execution modes do not consult Git or the primary.
    Isolated,
    /// The frontend already verified this pair against Git's worktree list.
    Primary(PathBuf),
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Pin {
    primary: PathBuf,
    directories: [Identity; 5],
    markers: [Document; 3],
    project_file: &'static str,
    project: [u8; 32],
    local: Option<[u8; 32]>,
}

// Accept Git's ordinary absolute links and worktrees created with
// --relative-paths. Resolve leading ".." lexically. Never open the target of
// a gitfile until it agrees with the already selected canonical directory.
fn target(base: &Path, path: &Path, prefix: &str) -> Result<(Document, PathBuf), CandidateError> {
    let (pin, raw) = document(path, true)?;
    let raw = raw.as_deref().ok_or_else(refused)?;
    let value = raw
        .strip_suffix('\n')
        .unwrap_or(raw)
        .strip_prefix(prefix)
        .ok_or_else(refused)?;
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(refused());
    }
    let mut result = base.to_owned();
    let mut ascend = true;
    for component in Path::new(value).components() {
        match component {
            Component::RootDir => {
                result = PathBuf::from("/");
                ascend = false;
            }
            Component::ParentDir if ascend && result.pop() => {}
            Component::Normal(part) => {
                result.push(part);
                ascend = false;
            }
            _ => return Err(refused()),
        }
    }
    Ok((pin.ok_or_else(refused)?, result))
}

impl Pin {
    pub(super) fn read(
        root: &Path,
        primary: &Path,
    ) -> Result<(Self, Option<String>), CandidateError> {
        if !primary.is_absolute()
            || primary == root
            || primary
                .components()
                .any(|p| matches!(p, Component::ParentDir))
        {
            return Err(refused());
        }
        let marker = root.join(".git");
        let (here, admin) = target(root, &marker, "gitdir: ")?;
        let common = primary.join(".git");
        let worktrees = common.join("worktrees");
        if admin.parent() != Some(worktrees.as_path()) {
            return Err(refused());
        }
        let parent = directory(primary)?;
        if parent == directory(root)? {
            return Err(refused());
        }
        let git = directory(&common)?;
        let entries = directory(&worktrees)?;
        let entry = directory(&admin)?;
        let (shared, shared_path) = target(&admin, &admin.join("commondir"), "")?;
        let (there, checkout) = target(&admin, &admin.join("gitdir"), "")?;
        if shared_path != common || checkout != marker {
            return Err(refused());
        }
        let project_file = family(primary)?;
        let hack = directory(&primary.join(".hack"))?;
        let (project, _) = document(&primary.join(project_file), true)?;
        let (local, text) = document(&primary.join(".hack/hack.local.json"), false)?;
        Ok((
            Self {
                primary: primary.to_owned(),
                directories: [parent, git, entries, entry, hack],
                markers: [here, shared, there],
                project_file,
                project: project.ok_or_else(refused)?.digest,
                local: local.map(|input| input.digest),
            },
            text,
        ))
    }

    pub(super) fn verify(&self, root: &Path) -> Result<(), CandidateError> {
        if Self::read(root, &self.primary)?.0 != *self {
            return Err(refused());
        }
        Ok(())
    }
}
