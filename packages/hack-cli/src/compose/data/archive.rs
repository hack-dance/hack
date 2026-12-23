//! The v1 manifest names logical keys and hashes of Docker identities.
//! Verify and stage the same stream, then pass only the staged file to
//! the helper. A rename in the supplied backup cannot change the import.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(super) const SCHEMA: &str = "hack.data-backup.v1";
pub(super) const DIGEST: &str = "hack.tree-digest.v1";
const SAFE: u64 = (1u64 << 53) - 1;

pub(super) fn hash(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", hack_runtime_core::Hex(Sha256::digest(data)))
}
pub(super) fn plain(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 251
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Labels {
    #[serde(rename = "com.docker.compose.project")]
    pub project: String,
    #[serde(rename = "com.docker.compose.volume")]
    pub volume: String,
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(super) struct Volume {
    pub key: String,
    pub name_sha256: String,
    pub driver: String,
    pub labels_sha256: Labels,
    pub file: String,
    pub tar_bytes: u64,
    pub tar_sha256: String,
    pub entries: u64,
    pub excluded_sockets: u64,
    pub content_digest: String,
}
impl Volume {
    fn valid(&self) -> bool {
        plain(&self.key)
            && self.file == format!("{}.tar", self.key)
            && self.entries > 0
            && self.entries <= SAFE
            && self.tar_bytes <= SAFE
            && self.excluded_sockets <= SAFE
            && [
                &self.name_sha256,
                &self.tar_sha256,
                &self.content_digest,
                &self.labels_sha256.project,
                &self.labels_sha256.volume,
            ]
            .into_iter()
            .all(|s| hex(s, 64))
    }
}
#[derive(Serialize, Deserialize)]
pub(super) struct Skip {
    pub key: String,
    pub reason: String,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Manifest {
    pub schema: String,
    pub project: String,
    pub branch: Option<String>,
    pub compose_project_sha256: String,
    pub created_at: String,
    pub hack_version: String,
    pub helper_image: String,
    pub digest_algorithm: String,
    pub volumes: Vec<Volume>,
    pub skipped: Vec<Skip>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tree {
    algorithm: String,
    pub digest: String,
    pub entries: u64,
    pub excluded_sockets: u64,
}
impl Tree {
    pub fn read(text: &str, label: &str, note: &str) -> Answer<Self> {
        serde_json::from_str::<Self>(text)
            .ok()
            .filter(|v| {
                v.algorithm == DIGEST
                    && hex(&v.digest, 64)
                    && (1..=SAFE).contains(&v.entries)
                    && v.excluded_sockets <= SAFE
            })
            .ok_or_else(|| {
                Failure::new(
                    "E_UNEXPECTED",
                    format!(
                        "The backup helper returned an unreadable digest for volume {label}; {note}"
                    ),
                )
            })
    }
    pub fn matches(&self, volume: &Volume) -> bool {
        self.digest == volume.content_digest && self.entries == volume.entries
    }
}

pub(super) struct Backup {
    pub path: PathBuf,
    pub id: String,
    pub manifest: Manifest,
    files: BTreeMap<String, File>,
}
fn invalid(path: &Path, why: &str) -> Failure {
    Failure::new(
        "E_BACKUP_INVALID",
        format!(
            "{} is not a usable hack data export backup: {why}. Nothing was changed.",
            path.display()
        ),
    )
}
fn parse(path: &Path, bytes: &[u8]) -> Answer<Manifest> {
    let malformed = || invalid(path, "manifest.json is not a hack.data-backup.v1 manifest");
    let mut raw: Value = serde_json::from_slice(bytes).map_err(|_| malformed())?;
    if raw.get("branch").is_none() || !raw["volumes"].is_array() || !raw["skipped"].is_array() {
        return Err(malformed());
    }
    let volumes = raw["volumes"].take();
    raw["volumes"] = json!([]);
    // Import maps the keys against the destination, never against a source
    // skip reason. Earlier clients may have written an unknown skip reason.
    raw["skipped"] = json!([]);
    let mut manifest: Manifest = serde_json::from_value(raw).map_err(|_| malformed())?;
    if manifest.schema != SCHEMA
        || manifest.digest_algorithm != DIGEST
        || !hex(&manifest.compose_project_sha256, 64)
    {
        return Err(malformed());
    }
    manifest.volumes = serde_json::from_value::<Vec<Volume>>(volumes)
        .ok()
        .filter(|items| items.iter().all(Volume::valid))
        .ok_or_else(|| invalid(path, "a volume record in manifest.json is malformed"))?;
    let mut seen = HashSet::new();
    if manifest.volumes.iter().any(|v| !seen.insert(&v.key)) {
        return Err(invalid(path, "manifest.json lists a volume key twice"));
    }
    Ok(manifest)
}

fn anonymous() -> io::Result<(File, File)> {
    let name = std::env::temp_dir().join(format!("hack-import-{}", process::uuid()?));
    let writer = OpenOptions::new()
        .write(true)
        .mode(0o600)
        .create_new(true)
        .open(&name)?;
    let read = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&name);
    let held = writer.metadata()?;
    let same = |m: &std::fs::Metadata| m.dev() == held.dev() && m.ino() == held.ino();
    if !same(&name.symlink_metadata()?) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    std::fs::remove_file(name)?;
    let reader = read?;
    if !same(&reader.metadata()?) || held.nlink() != 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok((writer, reader))
}
fn stage(path: &Path, volume: &Volume, signal: &AtomicUsize) -> Answer<File> {
    let name = &volume.file;
    let bad = |why: &str| invalid(path, &format!("{name} {why}"));
    let unreadable = || bad("is missing or unreadable");
    let mut source = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path.join(name))
        .map_err(|_| unreadable())?;
    let meta = source.metadata().map_err(|_| unreadable())?;
    if !meta.is_file() {
        return Err(bad("is not a regular file"));
    }
    if meta.len() != volume.tar_bytes {
        return Err(bad(&format!(
            "has {} bytes, the manifest records {}",
            meta.len(),
            volume.tar_bytes
        )));
    }
    let storage = || {
        Failure::new(
            "E_UNEXPECTED",
            "Could not stage the verified backup. Check temporary storage and retry.",
        )
    };
    let (mut writer, reader) = anonymous().map_err(|_| storage())?;
    let mut buf = vec![0; 128 * 1024];
    let mut digest = Sha256::new();
    let mut total = 0;
    loop {
        if signal.load(Ordering::Acquire) != 0 {
            return Err(Failure::changed());
        }
        let count = source.read(&mut buf).map_err(|_| unreadable())?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > volume.tar_bytes {
            return Err(bad("grew beyond its recorded size"));
        }
        digest.update(&buf[..count]);
        writer.write_all(&buf[..count]).map_err(|_| storage())?;
    }
    if total != volume.tar_bytes
        || format!("{:x}", hack_runtime_core::Hex(digest.finalize())) != volume.tar_sha256
    {
        return Err(bad("does not match its recorded sha256"));
    }
    Ok(reader)
}
impl Backup {
    pub fn open(path: PathBuf, signal: &AtomicUsize) -> Answer<Self> {
        if path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().ends_with(b".partial"))
        {
            return Err(invalid(
                &path,
                "it is an interrupted export (.partial), which is never a backup; use a completed backup directory",
            ));
        }
        if !path.symlink_metadata().is_ok_and(|v| v.is_dir()) {
            return Err(invalid(&path, "it is not a directory"));
        }
        let bytes=settings::read_regular(&path.join("manifest.json"),16*1024*1024).map_err(|_|invalid(&path,"it has no manifest.json (an export writes it last, so the backup is incomplete)"))?;
        let manifest = parse(&path, &bytes)?;
        let mut files = BTreeMap::new();
        for volume in &manifest.volumes {
            files.insert(volume.key.clone(), stage(&path, volume, signal)?);
        }
        Ok(Self {
            path,
            id: hash(&bytes),
            manifest,
            files,
        })
    }
    pub fn file(&self, key: &str) -> Answer<File> {
        let mut f = self
            .files
            .get(key)
            .ok_or_else(Failure::changed)?
            .try_clone()
            .map_err(|_| Failure::changed())?;
        f.rewind().map_err(|_| Failure::changed())?;
        Ok(f)
    }
}
