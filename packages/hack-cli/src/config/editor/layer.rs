//! Stable editor revisions include the checkout and directory identity. A
//! generated layer has no editable parent, even when the directory exists.
use super::*;
use hack_runtime_core::Hex;
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
};
use zeroize::Zeroizing;

#[derive(Serialize, PartialEq)]
struct Directory {
    path: PathBuf,
    device: u64,
    inode: u64,
}

fn directory(parent: &Path) -> Option<Option<Directory>> {
    if inputs::absent(parent) {
        return Some(None);
    }
    let m = parent.symlink_metadata().ok()?;
    if !m.is_dir() || parent.canonicalize().ok()? != parent {
        return None;
    }
    Some(Some(Directory {
        path: parent.to_owned(),
        device: m.dev(),
        inode: m.ino(),
    }))
}

fn writable(path: &Path) -> Option<bool> {
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: the name is NUL terminated and valid for the call.
    Some(unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 })
}

#[derive(PartialEq)]
pub(super) struct Layer {
    pub id: String,
    pub file: PathBuf,
    pub kind: &'static str,
    pub owner: &'static str,
    pub active: bool,
    pub inherited: bool,
    pub overlay: Option<String>,
    pub writable: bool,
    pub revision: String,
    pub text: Option<Zeroizing<String>>,
}
impl Layer {
    pub fn read(root: &Path, file: PathBuf, id: &str, active: bool) -> Option<Self> {
        let (index, overlay) = id
            .split_once(':')
            .map_or((id, None), |(n, s)| (n, Some(s.to_owned())));
        let (kind, owner) = match index {
            "1" => ("project", "shared"),
            "2" => ("compose", "shared"),
            "3" => ("env", "shared"),
            "4" | "5" => ("env", "local"),
            "6" => ("branch", "generated"),
            "7" | "8" => ("internal", "generated"),
            _ => return None,
        };
        let parent = file.parent()?;
        let dir = directory(parent)?;
        let generated = owner == "generated";
        let inherited = index == "4";
        let text = if dir.is_some() {
            inputs::document(&file)?
        } else if generated && inputs::absent(&file) {
            None
        } else {
            return None;
        };
        if text.as_ref().is_some_and(|s| s.len() > 512 * 1024) {
            return None;
        }
        let writable = active
            && !inherited
            && !generated
            && writable(parent)?
            && (text.is_none() || writable(&file)?);
        if directory(parent)? != dir {
            return None;
        }
        let revision = Self::hash(
            root,
            &file,
            if generated { None } else { dir },
            text.as_deref(),
        )?;
        Some(Self {
            id: id.to_owned(),
            file,
            kind,
            owner,
            active,
            inherited,
            overlay,
            writable,
            revision,
            text: text.map(Zeroizing::new),
        })
    }
    fn hash(
        root: &Path,
        file: &Path,
        dir: Option<Directory>,
        text: Option<&str>,
    ) -> Option<String> {
        let bytes = Zeroizing::new(serde_json::to_vec(&(root, file, dir, text)).ok()?);
        Some(format!("{:x}", Hex(Sha256::digest(bytes.as_slice()))))
    }
    pub fn contents(&self) -> Option<&str> {
        self.text.as_deref().map(String::as_str)
    }
    pub fn current(&self, root: &Path) -> Option<()> {
        (Self::read(root, self.file.clone(), &self.id, self.active)? == *self).then_some(())
    }
    pub fn legacy(&self) -> bool {
        self.file.ends_with("hack.toml")
    }
    pub fn public(&self, keys: &BTreeSet<String>, invalid: bool) -> Option<Value> {
        let mut hidden = self.legacy()
            || invalid
            || (self.kind == "env"
                && self
                    .contents()
                    .is_some_and(|raw| serde_yaml_ng::from_str::<Yaml>(raw).is_err()));
        let source = if let Some(raw) = self.contents().filter(|_| !hidden) {
            let slots = if self.file.extension()? == "json" {
                privacy::json(raw)?.1
            } else if self.kind == "env" {
                privacy::yaml(raw, false, keys)?
            } else {
                privacy::yaml(raw, true, &BTreeSet::new())?
            };
            hidden = slots.hidden || !slots.spans.is_empty();
            if slots.hidden {
                None
            } else {
                Some(slots.scrub(raw)?)
            }
        } else {
            None
        };
        let mut layer = json!({
            "id":self.id,"file":privacy::file(&self.file)?,"kind":self.kind,
            "ownership":self.owner,"active":self.active,"revision":self.revision,
            "writable":self.writable&&!self.legacy(),"source":source,
            "source_writable":self.writable&&source.is_some()&&matches!(self.kind,"project"|"compose"),
            "hidden":hidden,"exists":self.text.is_some(),
        });
        if self.inherited {
            layer["inherited"] = json!(true);
        }
        if let Some(name) = &self.overlay {
            layer["overlay"] = json!(name);
        }
        Some(layer)
    }
}
