//! Shared disk format for upgrade, environment migration and rollback.
//! A missing 'after' is malformed. A null 'after' is an unrecorded write.
use crate::{output, process::uuid, settings};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub(super) const LIMIT: usize = 16 * 1024 * 1024;
pub(super) const FILE_LIMIT: usize = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Image {
    Absent,
    File {
        size: usize,
        mode: u32,
        sha256: String,
    },
}
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub(crate) path: PathBuf,
    pub(crate) label: String,
    pub(crate) before: Image,
    #[serde(deserialize_with = "required")]
    pub(crate) after: Option<Image>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Manifest {
    pub(crate) version: u8,
    pub(crate) kind: String,
    pub(crate) id: String,
    pub(crate) purpose: String,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    pub(crate) entries: Vec<Entry>,
}

/// A missing field must not become an explicit null during recovery.
pub(super) fn required<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    data: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(data)
}

pub(super) fn hash(bytes: &[u8]) -> String {
    format!("{:x}", hack_runtime_core::Hex(Sha256::digest(bytes)))
}

impl Image {
    pub(super) fn file(bytes: &[u8], mode: u32) -> Self {
        Self::File {
            size: bytes.len(),
            mode: mode & 0o7777,
            sha256: hash(bytes),
        }
    }

    fn valid(&self) -> bool {
        match self {
            Self::Absent => true,
            Self::File { size, mode, sha256 } => {
                *size <= FILE_LIMIT
                    && *mode <= 0o7777
                    && sha256.len() == 64
                    && sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            }
        }
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() <= 128
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

impl Manifest {
    pub(super) fn create(purpose: &str, entries: Vec<Entry>) -> Option<Self> {
        let stamp = output::now();
        let id = format!(
            "{}Z-{}",
            stamp[..19].replace(['-', ':'], ""),
            &uuid().ok()?[..8]
        );
        Some(Self {
            version: 1,
            kind: "hack-upgrade-snapshot".into(),
            id,
            purpose: purpose.into(),
            created_at: stamp.clone(),
            updated_at: stamp,
            entries,
        })
    }

    pub(super) fn validated(bytes: &[u8], base: &Path) -> Option<Self> {
        let manifest: Self = serde_json::from_slice(bytes).ok()?;
        if manifest.version != 1
            || manifest.kind != "hack-upgrade-snapshot"
            || !valid_id(&manifest.id)
            || base.file_name()?.to_str()? != manifest.id
        {
            return None;
        }
        let mut seen = HashSet::new();
        for entry in &manifest.entries {
            let path = &entry.path;
            if !path.is_absolute()
                || path.to_str()?.contains('\0')
                || settings::absolute(path)?.as_os_str() != path.as_os_str()
                || !seen.insert(path)
                || !entry.before.valid()
                || entry.after.as_ref().is_some_and(|s| !s.valid())
            {
                return None;
            }
        }
        Some(manifest)
    }
}
