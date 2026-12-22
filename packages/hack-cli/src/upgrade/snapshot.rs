//! Snapshot storage. Keep bytes out of diagnostics and out of the
//! checkout. Publish the manifest last so a killed writer never advertises
//! a snapshot before all of its content is durable.
use super::{
    manifest::{Entry, FILE_LIMIT, Image, LIMIT, Manifest},
    targets::Target,
};
use crate::{saved::Directory, settings};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env,
    ffi::CString,
    fs::{self, Metadata, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

pub(super) type Bytes = Zeroizing<Vec<u8>>;
type Problem = &'static str;

pub(super) fn root() -> Option<PathBuf> {
    settings::absolute(&settings::home()?.join("upgrade/snapshots"))
}

pub(super) fn git_environment() -> bool {
    env::var_os("GIT_DIR").is_some() || env::var_os("GIT_WORK_TREE").is_some()
}

pub(super) fn inside_git(dir: &Path) -> bool {
    dir.ancestors()
        .any(|p| p.join(".git").symlink_metadata().is_ok())
}

fn canonical(path: &Path) -> Option<PathBuf> {
    for base in path.ancestors() {
        match base.canonicalize() {
            Ok(real) => return Some(real.join(path.strip_prefix(base).ok()?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            _ => return None,
        }
    }
    None
}

pub(super) fn mkdir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

fn private(path: &Path) -> Result<Directory, Problem> {
    let meta = path.symlink_metadata().map_err(|_| "unwritable")?;
    if meta.is_symlink() {
        return Err("symlink");
    }
    if !meta.is_dir() {
        return Err("not-a-directory");
    }
    // SAFETY: getuid has no preconditions.
    if meta.uid() != unsafe { libc::getuid() } {
        return Err("not-owned");
    }
    if meta.mode() & 0o077 != 0 {
        return Err("not-private");
    }
    let real = path.canonicalize().map_err(|_| "unwritable")?;
    let dir = Directory::hold(&real, true).ok_or("unwritable")?;
    if !same(&meta, &dir.path().metadata().map_err(|_| "unwritable")?) {
        return Err("unwritable");
    }
    Ok(dir)
}

fn ensure(path: &Path) -> Result<Directory, Problem> {
    let resolved = canonical(path).ok_or("unwritable")?;
    if git_environment() || inside_git(path) || inside_git(&resolved) {
        return Err("inside-working-tree");
    }
    mkdir(path).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists | io::ErrorKind::NotADirectory => "not-a-directory",
        _ => "unwritable",
    })?;
    let dir = private(path)?;
    if inside_git(dir.path()) {
        return Err("inside-working-tree");
    }
    if dir.path() != resolved {
        return Err("unwritable");
    }
    Ok(dir)
}

pub(super) fn same(a: &Metadata, b: &Metadata) -> bool {
    a.ino() == b.ino()
        && a.dev() == b.dev()
        && a.mode() == b.mode()
        && a.uid() == b.uid()
        && a.len() == b.len()
        && a.mtime() == b.mtime()
        && a.mtime_nsec() == b.mtime_nsec()
        && a.ctime() == b.ctime()
        && a.ctime_nsec() == b.ctime_nsec()
}

pub(super) fn read(
    path: &Path,
    limit: usize,
    secret: bool,
) -> Result<Option<(Metadata, Bytes)>, Problem> {
    let meta = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(_) => return Err("unreadable"),
    };
    if meta.is_symlink() {
        return Err("symlink");
    }
    if !meta.is_file() {
        return Err("not-a-file");
    }
    if meta.len() > limit as u64 {
        return Err("too-large");
    }
    // SAFETY: getuid has no preconditions.
    if secret && (meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::getuid() }) {
        return Err("unreadable");
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .map_err(|_| "unreadable")?;
    let check = || {
        if same(&file.metadata().map_err(|_| "unreadable")?, &meta)
            && same(&path.symlink_metadata().map_err(|_| "unreadable")?, &meta)
        {
            Ok(())
        } else {
            Err("unreadable")
        }
    };
    check()?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(meta.len() as usize));
    (&file)
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "unreadable")?;
    if bytes.len() > limit {
        return Err("too-large");
    }
    check()?;
    if bytes.len() as u64 != meta.len() {
        return Err("unreadable");
    }
    Ok(Some((meta, bytes)))
}

pub(super) fn inspect(path: &Path) -> Result<(Image, Bytes), Problem> {
    Ok(match read(path, FILE_LIMIT, false)? {
        None => (Image::Absent, Zeroizing::new(Vec::new())),
        Some((m, b)) => (Image::file(&b, m.mode()), b),
    })
}

pub(super) struct Snapshot {
    pub dir: Directory,
    pub manifest: Manifest,
    pub path: PathBuf,
    observed: Metadata,
    blobs: Directory,
}

impl Snapshot {
    pub(super) fn load(path: &Path) -> Option<Self> {
        if path.file_name()? != "manifest.json" {
            return None;
        }
        let base = path.parent()?;
        let dir = private(base).ok()?;
        let blobs = private(&dir.path().join("blobs")).ok()?;
        let (observed, bytes) = read(&dir.path().join("manifest.json"), LIMIT, true).ok()??;
        let manifest = Manifest::validated(&bytes, base)?;
        blobs.check()?;
        dir.check()?;
        Some(Self {
            dir,
            manifest,
            path: path.to_owned(),
            observed,
            blobs,
        })
    }

    pub(super) fn current(&self) -> Option<()> {
        self.dir.check()?;
        // No quadratic manifest re-parsing. Replacing, editing or relinking
        // the original changes its identity or change time.
        self.blobs.check()?;
        (self.path.parent()?.canonicalize().ok()? == self.dir.path()
            && same(&self.path.symlink_metadata().ok()?, &self.observed))
        .then_some(())
    }

    pub(super) fn blob(&self, image: &Image) -> Option<Bytes> {
        let Image::File { sha256, size, .. } = image else {
            return None;
        };
        let blobs = &self.blobs;
        blobs.check()?;
        let (_, bytes) = read(&blobs.path().join(sha256), *size, true).ok()??;
        if bytes.len() != *size || &super::manifest::hash(&bytes) != sha256 {
            return None;
        }
        blobs.check()?;
        self.dir.check()?;
        Some(bytes)
    }
}

fn store(dir: &Directory, manifest: &Manifest, blobs: BTreeMap<String, Bytes>) -> Option<()> {
    let bytes = serde_json::to_vec_pretty(manifest).ok()?;
    if bytes.len() > LIMIT {
        return None;
    }
    let dest = dir.claim_child(&manifest.id)??;
    let content = dest.claim_child("blobs")??;
    for (hash, bytes) in blobs {
        let name = CString::new(hash).ok()?;
        content
            .publish_secret(&name, &bytes, true, || Ok(()))
            .ok()?;
    }
    content.sync().ok()?;
    dest.publish_secret(c"manifest.json", &bytes, true, || {
        content
            .check()
            .ok_or_else(|| io::Error::other("Snapshot moved"))
    })
    .ok()?;
    dest.sync().ok()?;
    dir.sync().ok()
}

pub(super) fn create(root: &Path, purpose: &str, targets: Vec<Target>) -> Result<Snapshot, Value> {
    let mut entries = Vec::new();
    let mut refused = Vec::new();
    let mut blobs = BTreeMap::new();
    let mut seen = std::collections::HashSet::new();
    let resolved = canonical(root);
    for Target { path, label } in targets {
        let read = if !path.is_absolute() {
            Err("not-absolute")
        } else if !seen.insert(path.clone()) {
            Err("duplicate")
        } else if path.starts_with(root)
            || resolved
                .as_ref()
                .is_some_and(|d| canonical(&path).is_some_and(|p| p.starts_with(d)))
        {
            Err("inside-snapshot-root")
        } else {
            inspect(&path)
        };
        match read {
            Err(reason) => refused.push(json!({"path":path,"label":label,"reason":reason})),
            Ok((before, bytes)) => {
                if let Image::File { sha256, .. } = &before {
                    blobs.entry(sha256.clone()).or_insert(bytes);
                }
                entries.push(Entry {
                    path,
                    label,
                    before,
                    after: None,
                });
            }
        }
    }
    if !refused.is_empty() {
        return Err(json!({"status":"refused","reason":"targets","targets":refused}));
    }
    let problem = |reason: Problem| json!({"status":"refused","reason":"root","root":root,"rootReason":reason});
    let dir = ensure(root).map_err(problem)?;
    let manifest = Manifest::create(purpose, entries).ok_or_else(|| problem("unwritable"))?;
    let path = root.join(&manifest.id).join("manifest.json");
    store(&dir, &manifest, blobs).ok_or_else(|| problem("unwritable"))?;
    Snapshot::load(&path)
        .filter(|s| s.manifest == manifest)
        .ok_or_else(|| problem("unwritable"))
}
