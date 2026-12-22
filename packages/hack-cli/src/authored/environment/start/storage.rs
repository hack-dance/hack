//! A mounted persistent volume needs the enrolled guest witness. Keep the
//! manifest, executable and private install directory pinned from selection
//! through launch. The runtime independently checks the ELF and digest.
use super::lower_hex;
use crate::{native::RuntimeFile, saved::Directory};
use hack_config_compiler::model::{Mount, Plan};
use hack_runtime_core::provider::graph::native::StorageTool;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

const FILE: &str = "hack-storage-root-witness";
const MANIFEST: &str = "native-storage-tool.json";

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Manifest {
    version: u8,
    kind: String,
    platform: String,
    architecture: String,
    file: String,
    sha256: String,
    bytes: u64,
    source_revision: String,
}

pub(super) struct Storage(Option<Box<Witness>>);

struct Witness {
    parent: PathBuf,
    directory: Directory,
    manifest: RuntimeFile,
    tool: RuntimeFile,
    digest: String,
    identity: [u8; 32],
}

fn artifact(path: &Path, limit: u64) -> Option<(RuntimeFile, fs::Metadata)> {
    let held = RuntimeFile::open(path)?;
    let m = path.symlink_metadata().ok()?;
    // SAFETY: getuid takes no pointers or arguments.
    if m.uid() != unsafe { libc::getuid() }
        || m.nlink() != 1
        || m.mode() & 0o022 != 0
        || !(1..=limit).contains(&m.len())
    {
        return None;
    }
    held.check(path)?;
    Some((held, m))
}

impl Storage {
    pub(super) fn select(plan: &Plan, binary: &Path) -> Option<Self> {
        if !plan
            .services
            .values()
            .chain(plan.jobs.values())
            .flat_map(|w| &w.mounts)
            .any(|m| matches!(m, Mount::Storage { .. }))
        {
            return Some(Self(None));
        }
        if !binary.is_absolute() {
            return None;
        }
        let parent = binary.parent()?.canonicalize().ok()?;
        let directory = Directory::hold(&parent, true)?;
        let path = parent.join(MANIFEST);
        let (manifest, meta) = artifact(&path, 4096)?;
        let bytes = manifest.read(&path, 4096)?;
        let doc: Manifest =
            serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).ok()?;
        if doc.version != 1
            || doc.kind != "native-storage-root-witness"
            || doc.platform != "linux"
            || doc.architecture != "arm64"
            || doc.file != FILE
            || !lower_hex(&doc.sha256, 64)
            || !lower_hex(&doc.source_revision, 40)
            || !(64..=2 * 1024 * 1024).contains(&doc.bytes)
        {
            return None;
        }
        let path = parent.join(FILE);
        let (tool, file) = artifact(&path, doc.bytes)?;
        if file.len() != doc.bytes || file.mode() & 0o100 == 0 {
            return None;
        }
        StorageTool::read(&path, &doc.sha256).ok()?;
        // Bind both sides of the internal launch protocol to the same files,
        // including a replacement with identical manifest contents.
        let mut hash = Sha256::new();
        hash.update(&bytes);
        for m in [meta, file] {
            hash.update(m.dev().to_be_bytes());
            hash.update(m.ino().to_be_bytes());
            hash.update(m.ctime().to_be_bytes());
            hash.update(m.ctime_nsec().to_be_bytes());
        }
        let held = Self(Some(Box::new(Witness {
            parent,
            directory,
            manifest,
            tool,
            digest: doc.sha256,
            identity: hash.finalize().into(),
        })));
        held.check(binary)?;
        Some(held)
    }

    pub(super) fn identity(&self) -> Option<[u8; 32]> {
        self.0.as_ref().map(|w| w.identity)
    }
    pub(super) fn check(&self, binary: &Path) -> Option<()> {
        if let Some(w) = &self.0 {
            w.directory.check()?;
            if binary.parent()?.canonicalize().ok()? != w.parent {
                return None;
            }
            w.manifest.check(&w.parent.join(MANIFEST))?;
            w.tool.check(&w.parent.join(FILE))?;
            w.directory.check()?;
        }
        Some(())
    }
    pub(super) fn arguments(&self, cmd: &mut Command) {
        if let Some(w) = &self.0 {
            cmd.arg("--storage-witness-tool")
                .arg(w.parent.join(FILE))
                .arg("--expect-storage-witness-tool")
                .arg(&w.digest);
        }
    }
}
