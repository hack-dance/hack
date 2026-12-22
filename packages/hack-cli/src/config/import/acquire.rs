use super::{UNSAFE, Value, Zeroizing};
use crate::{
    config::legacy,
    inputs::{self, Format},
};
use std::{fs::Metadata, io, os::unix::fs::MetadataExt, path::Path};

type Id = (u64, u64);
fn directory(path: &Path) -> Option<Id> {
    let m = path.symlink_metadata().ok()?;
    (m.is_dir() && path.canonicalize().ok()? == path).then_some((m.dev(), m.ino()))
}

#[derive(PartialEq)]
struct Revision {
    identity: (u64, u64, i64, i64, u64),
    mode: u32,
    uid: u32,
    modified: (i64, i64),
}
impl Revision {
    fn new(m: Metadata) -> Option<Self> {
        (m.is_file() && m.nlink() == 1 && m.mode() & 0o444 != 0).then(|| Self {
            identity: inputs::identity(&m),
            mode: m.mode(),
            uid: m.uid(),
            modified: (m.mtime(), m.mtime_nsec()),
        })
    }
}
#[derive(PartialEq)]
pub(super) struct File {
    pub text: Zeroizing<String>,
    revision: Revision,
}
impl File {
    fn read(path: &Path) -> Option<Self> {
        let revision = Revision::new(path.symlink_metadata().ok()?)?;
        let text = Zeroizing::new(inputs::document(path)??);
        if revision != Revision::new(path.symlink_metadata().ok()?)? {
            return None;
        }
        Some(Self { text, revision })
    }
}

#[derive(PartialEq)]
pub(super) struct Sources {
    root: Id,
    dir: Id,
    git: Option<(usize, Id)>,
    pub config: File,
    pub compose: File,
}

fn layout(root: &Path) -> Result<Option<(usize, Id)>, &'static str> {
    for (n, ancestor) in root.ancestors().enumerate() {
        if n >= 64 {
            return Err(UNSAFE);
        }
        match ancestor.join(".git").symlink_metadata() {
            Ok(m) if m.is_dir() => return Ok(Some((n, (m.dev(), m.ino())))),
            Ok(_) => return Err("git_file_layout_outside_first_slice"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err(UNSAFE),
        }
    }
    Ok(None)
}

impl Sources {
    pub fn read(root: &Path) -> Result<Self, &'static str> {
        let dir = root.join(".hack");
        let root_id = directory(root).ok_or(UNSAFE)?;
        let dir_id = directory(&dir).ok_or(UNSAFE)?;
        let config = dir.join("hack.config.json");
        let compose = dir.join("docker-compose.yml");
        if legacy::inspect_root(root) != Some(Format::Legacy)
            || [
                ".hack/hack.toml",
                ".dev/hack.toml",
                ".dev/hack.config.json",
                ".dev/docker-compose.yml",
            ]
            .iter()
            .any(|p| !inputs::absent(&root.join(p)))
            || !(inputs::present(&config) == Some(true) && inputs::present(&compose) == Some(true))
        {
            return Err(UNSAFE);
        }
        if [".env", ".hack/.env", ".hack/hack.local.json"]
            .iter()
            .any(|p| !inputs::absent(&root.join(p)))
        {
            return Err("local_or_dotenv_input_outside_first_slice");
        }
        let git = layout(root)?;
        let config = File::read(&config).ok_or(UNSAFE)?;
        if serde_json::from_str::<Value>(&config.text)
            .is_ok_and(|v| v.get("schema_version").is_some())
        {
            return Err(UNSAFE);
        }
        Ok(Self {
            root: root_id,
            dir: dir_id,
            git,
            config,
            compose: File::read(&compose).ok_or(UNSAFE)?,
        })
    }
    pub fn fresh(&self, root: &Path) -> bool {
        Self::read(root).as_ref().is_ok_and(|again| again == self)
    }
}
