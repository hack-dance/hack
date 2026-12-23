//! Project the already-verified registry archive to the OCI layout that
//! BuildKit reads locally. No path or link from the tar is ever extracted.
//! Keep the authenticated config and layer bytes, and normalize Docker and
//! OCI media types in the new, single-platform manifest.
use super::{
    BuildBase, CandidateError, Descriptor, ManifestProof, PlatformPolicy, layer_extension,
};
use crate::provider::state;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const CONFIG: &str = "application/vnd.oci.image.config.v1+json";

fn invalid() -> CandidateError {
    CandidateError::new(
        "direct_build_archive",
        "The selected build base does not match the verified archive.",
    )
}

struct Blob {
    file: String,
    digest: String,
    size: u64,
    media: String,
}

impl Blob {
    fn descriptor(&self) -> Value {
        json!({"mediaType":self.media, "digest":self.digest, "size":self.size})
    }
    fn layer(i: usize, desc: Descriptor) -> Result<Self, CandidateError> {
        let ext = layer_extension(&desc.media_type)?;
        let suffix = match ext {
            "tar.gz" => "+gzip",
            "tar.zst" => "+zstd",
            "tar" => "",
            _ => return Err(invalid()),
        };
        Ok(Self {
            file: format!("layer-{i}.{ext}"),
            digest: desc.digest,
            size: desc.size,
            media: format!("application/vnd.oci.image.layer.v1.tar{suffix}"),
        })
    }
}

pub(in crate::provider) struct Layout {
    blobs: Vec<Blob>,
    manifest: Vec<u8>,
    pub(in crate::provider) digest: String,
    pub(in crate::provider) bytes: u64,
}

impl ManifestProof {
    pub(in crate::provider) fn layout(
        &self,
        base: &BuildBase,
        limit: u64,
    ) -> Result<Layout, CandidateError> {
        if self.verified_build_base(&base.pinned_reference, limit)? != *base {
            return Err(invalid());
        }
        let (selected, _) =
            self.verified_manifest(&base.pinned_reference, PlatformPolicy::Native)?;
        let config = selected.config.ok_or_else(invalid)?;
        let mut blobs = vec![Blob {
            file: format!(
                "{}.json",
                config.digest.strip_prefix("sha256:").ok_or_else(invalid)?
            ),
            size: config.size,
            digest: config.digest,
            media: CONFIG.into(),
        }];
        for (i, layer) in selected.layers.into_iter().enumerate() {
            blobs.push(Blob::layer(i, layer)?);
        }
        let manifest = serde_json::to_vec(&json!({
            "schemaVersion":2, "mediaType":MANIFEST, "config":blobs[0].descriptor(),
            "layers":blobs[1..].iter().map(Blob::descriptor).collect::<Vec<_>>(),
        }))
        .map_err(|_| invalid())?;
        let digest = format!("sha256:{:x}", crate::Hex(Sha256::digest(&manifest)));
        let bytes = blobs
            .iter()
            .try_fold(0_u64, |sum, b| sum.checked_add(b.size))
            .ok_or_else(invalid)?;
        Ok(Layout {
            blobs,
            manifest,
            digest,
            bytes,
        })
    }
}

fn create(path: &Path) -> Result<File, CandidateError> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(state::io)
}

fn hex(digest: &str) -> Result<&str, CandidateError> {
    digest
        .strip_prefix("sha256:")
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(invalid)
}

impl Layout {
    pub(in crate::provider) fn stage(
        &self,
        path: &Path,
        destination: &Path,
    ) -> Result<(), CandidateError> {
        let source = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(state::io)?;
        if !source.metadata().map_err(state::io)?.is_file() {
            return Err(invalid());
        }
        let root = destination.join("blobs/sha256");
        state::private_directory(&root)?;
        let mut archive = tar::Archive::new(source);
        let mut entries = archive.entries().map_err(|_| invalid())?;
        let mut written = BTreeSet::new();
        let mut buffer = vec![0; 128 * 1024];
        for expected in &self.blobs {
            let mut entry = entries.next().ok_or_else(invalid)?.map_err(|_| invalid())?;
            if !entry.header().entry_type().is_file()
                || entry.size() != expected.size
                || entry.path_bytes().as_ref() != expected.file.as_bytes()
            {
                return Err(invalid());
            }
            let id = hex(&expected.digest)?;
            let mut output = if written.insert(id) {
                Some(create(&root.join(id))?)
            } else {
                None
            };
            let mut digest = Sha256::new();
            let mut bytes = 0_u64;
            loop {
                let count = entry.read(&mut buffer).map_err(|_| invalid())?;
                if count == 0 {
                    break;
                }
                digest.update(&buffer[..count]);
                bytes += count as u64;
                if let Some(out) = &mut output {
                    out.write_all(&buffer[..count]).map_err(state::io)?;
                }
            }
            if bytes != expected.size || format!("{:x}", crate::Hex(digest.finalize())) != id {
                return Err(invalid());
            }
        }
        let end = entries.next().ok_or_else(invalid)?.map_err(|_| invalid())?;
        if !end.header().entry_type().is_file()
            || end.path_bytes().as_ref() != b"manifest.json"
            || end.size() > super::MAX_METADATA as u64
        {
            return Err(invalid());
        }
        drop(end);
        if entries.next().is_some() {
            return Err(invalid());
        }
        create(&root.join(hex(&self.digest)?))?
            .write_all(&self.manifest)
            .map_err(state::io)?;
        state::write(
            &destination.join("index.json"),
            &json!({
                "schemaVersion":2, "manifests":[{"mediaType":MANIFEST,"digest":self.digest,"size":self.manifest.len()}]
            }),
        )?;
        state::write(
            &destination.join("oci-layout"),
            &json!({"imageLayoutVersion":"1.0.0"}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::registry_image::digest;
    use std::fs;

    // Exercise the same proof parser and descriptor checks as registry acquisition.
    fn fixture() -> (Layout, Vec<u8>) {
        let config = br#"{"architecture":"arm64","os":"linux"}"#.to_vec();
        let layer = json!({
            "mediaType": "application/vnd.docker.image.rootfs.diff.tar.gzip",
            "digest": digest(b"layer"), "size": 5,
        });
        let manifest = serde_json::to_vec(&json!({
            "schemaVersion": 2, "mediaType": MANIFEST,
            "config": {"mediaType": CONFIG, "digest": digest(&config), "size":config.len()},
            "layers": [layer, layer],
        }))
        .unwrap();
        let pinned = format!("docker.io/library/fixture@{}", digest(&manifest));
        let proof = ManifestProof::new(manifest, None, config.clone()).unwrap();
        let mut base = proof.verified_build_base(&pinned, 1 << 20).unwrap();
        let layout = proof.layout(&base, 1 << 20).unwrap();
        assert!(proof.layout(&base, 1).is_err());
        base.image_id = digest(b"unrelated");
        assert!(proof.layout(&base, 1 << 20).is_err());
        (layout, config)
    }

    fn entry(archive: &mut tar::Builder<File>, name: &str, bytes: &[u8], kind: tar::EntryType) {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(kind);
        h.set_size(bytes.len() as u64);
        h.set_mode(0o644);
        // Include a traversal name in the refusal cases without asking tar to sanitize it.
        h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        h.set_cksum();
        archive.append(&h, bytes).unwrap();
    }

    #[test]
    fn local_layout_rechecks_even_repeated_layers_and_publishes_only_verified_blobs() {
        let (layout, config) = fixture();
        let root = crate::private_test_root(
            &std::env::temp_dir().canonicalize().unwrap(),
            "build-layout",
        );
        for case in [
            "valid",
            "config",
            "order",
            "digest",
            "size",
            "link",
            "traversal",
            "missing",
            "extra",
        ] {
            let src = root.join("base.tar");
            let dest = root.join(case);
            let mut archive = tar::Builder::new(File::create(&src).unwrap());
            let regular = tar::EntryType::Regular;
            let mut bytes = config.clone();
            if case == "config" {
                bytes[0] ^= 1;
            }
            entry(&mut archive, &layout.blobs[0].file, &bytes, regular);
            entry(
                &mut archive,
                if case == "order" {
                    "layer-1.tar.gz"
                } else {
                    "layer-0.tar.gz"
                },
                b"layer",
                regular,
            );
            entry(
                &mut archive,
                if case == "traversal" {
                    "../escape"
                } else {
                    "layer-1.tar.gz"
                },
                match case {
                    "digest" => b"other",
                    "size" => b"layer!",
                    _ => b"layer",
                },
                if case == "link" {
                    tar::EntryType::Symlink
                } else {
                    regular
                },
            );
            if case != "missing" {
                entry(&mut archive, "manifest.json", b"[]", regular);
            }
            if case == "extra" {
                entry(&mut archive, "extra", b"unused", regular);
            }
            drop(archive.into_inner().unwrap());
            let result = layout.stage(&src, &dest);
            if case != "valid" {
                assert!(result.is_err(), "{case}");
                assert!(!dest.join("index.json").exists());
                assert!(!root.join("escape").exists());
                continue;
            }
            result.unwrap();
            let blobs = dest.join("blobs/sha256");
            assert_eq!(fs::read_dir(&blobs).unwrap().count(), 3);
            assert_eq!(layout.bytes, config.len() as u64 + 10);
            let index: Value = state::read(&dest.join("index.json")).unwrap();
            assert_eq!(index["manifests"][0]["digest"], layout.digest);
            let manifest = fs::read(blobs.join(hex(&layout.digest).unwrap())).unwrap();
            assert_eq!(digest(&manifest), layout.digest);
            let manifest: Value = serde_json::from_slice(&manifest).unwrap();
            let layers = manifest["layers"].as_array().unwrap();
            assert_eq!(layers.len(), 2);
            assert_eq!(layers[0], layers[1]);
            assert_eq!(
                layers[0]["mediaType"],
                "application/vnd.oci.image.layer.v1.tar+gzip"
            );
            for (id, expected) in [
                (&layout.blobs[0].digest, &config[..]),
                (&layout.blobs[1].digest, &b"layer"[..]),
            ] {
                assert_eq!(fs::read(blobs.join(hex(id).unwrap())).unwrap(), expected);
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
}
