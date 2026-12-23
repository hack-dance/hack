//! Explicit provisioning for the disposable Linux builder. The cache holds
//! only the pinned upstream tarball. A build gets three verified files in a
//! fresh guest root. None is executable by the host's launch path.
use super::{
    Candidate, CandidateError, FilePin, FileResult, Pins, download, download_directory, state,
};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

const TOOLS: [(&str, u64, &str); 3] = [
    (
        "buildctl",
        32_930_867,
        "85baee0a6b7cb49815a565ff3eab5278c91506c395a44864112a9e8dde84e0c9",
    ),
    (
        "buildkit-runc",
        13_333_496,
        "33b38e7d380c79941f355e6fd9f0189ec457fad72d0c894f918a5ecebe06b3b2",
    ),
    (
        "buildkitd",
        75_653_961,
        "06f6723f3bdb52888d35d50cff9bc5ca1a7306d25accad7d86d789efce2ae541",
    ),
];

fn invalid() -> CandidateError {
    CandidateError::new(
        "direct_builder_invalid",
        "Cannot verify the isolated image builder. Run hack native setup --accept-downloads to prepare it.",
    )
}

pub(in crate::provider) fn pin() -> Result<FilePin, CandidateError> {
    let pins: Pins =
        serde_json::from_str(include_str!("../../../provider-pins.json")).map_err(|_| invalid())?;
    download::validate_pin(&pins.buildkit)?;
    Ok(pins.buildkit)
}

pub(super) fn install(candidate: &Candidate) -> Result<FileResult, CandidateError> {
    let _lock = state::Lock::acquire(&candidate.state_root.join("setup"))?;
    let cache = download_directory(candidate);
    state::private_directory(&cache)?;
    download::acquire(&download::client()?, &cache, &pin()?)
}

/// Offline equivalent of the explicit setup download. It never opens a client.
pub fn prepare_oci_builder(candidate: &Candidate, input: &Path) -> Result<(), CandidateError> {
    let _lock = state::Lock::acquire(&candidate.state_root.join("setup"))?;
    let cache = download_directory(candidate);
    state::private_directory(&cache)?;
    download::cache_offline(input, &cache, &pin()?)
}

/// A missing optional component can choose compatibility only before
/// enrollment. An unsafe or damaged installation is never treated as absent.
pub(in crate::provider) fn available(candidate: &Candidate) -> Result<bool, CandidateError> {
    let pin = pin()?;
    let cache = download_directory(candidate);
    crate::reject_aliased_state(&cache)?;
    match cache.join(pin.name()?).symlink_metadata() {
        Ok(meta) => {
            state::check_private_directory(&cache)?;
            if !meta.is_file()
                || meta.uid() != unsafe { libc::geteuid() }
                || meta.mode() & 0o077 != 0
                || meta.nlink() != 1
                || meta.len() != pin.size_bytes
            {
                return Err(invalid());
            }
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(invalid()),
    }
}

pub(in crate::provider) fn stage(candidate: &Candidate, bin: &Path) -> Result<(), CandidateError> {
    let pin = pin()?;
    let cache = download_directory(candidate);
    state::check_private_directory(&cache)?;
    let file = download::verified_archive(&cache.join(pin.name()?), &pin)?;
    extract(GzDecoder::new(file).take(384 * 1024 * 1024), bin, &TOOLS)
}

fn extract(
    reader: impl Read,
    bin: &Path,
    tools: &[(&str, u64, &str)],
) -> Result<(), CandidateError> {
    let mut archive = tar::Archive::new(reader);
    let mut count = 0;
    for entry in archive.entries().map_err(|_| invalid())? {
        let mut entry = entry.map_err(|_| invalid())?;
        let path = entry.path().map_err(|_| invalid())?;
        let Some((name, bytes, digest)) = tools
            .iter()
            .find(|(name, _, _)| path == Path::new("bin").join(name))
        else {
            continue;
        };
        if !entry.header().entry_type().is_file() || entry.size() != *bytes {
            return Err(invalid());
        }
        let mut target = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(bin.join(name))
            .map_err(state::io)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0; 128 * 1024];
        let mut copied = 0;
        loop {
            let n = entry.read(&mut buf).map_err(|_| invalid())?;
            if n == 0 {
                break;
            }
            copied += n as u64;
            hasher.update(&buf[..n]);
            target.write_all(&buf[..n]).map_err(state::io)?;
        }
        if copied != *bytes || format!("{:x}", crate::Hex(hasher.finalize())) != *digest {
            return Err(invalid());
        }
        target
            .set_permissions(fs::Permissions::from_mode(0o700))
            .map_err(state::io)?;
        count += 1;
    }
    if count != tools.len() {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_only_known_binaries_and_rejects_incomplete_or_changed_inputs() {
        let mut tar = tar::Builder::new(Vec::new());
        for name in ["bin/other", "bin/buildctl"] {
            let mut h = tar::Header::new_gnu();
            h.set_mode(0o755);
            h.set_size(3);
            h.set_cksum();
            tar.append_data(&mut h, name, &b"foo"[..]).unwrap();
        }
        let bytes = tar.into_inner().unwrap();
        let digest = format!("{:x}", crate::Hex(Sha256::digest(b"foo")));
        let dir = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(state::scratch_id().unwrap());
        state::private_directory(&dir).unwrap();
        assert!(extract(&bytes[..], &dir, &[("buildkitd", 3, &digest)]).is_err());
        assert!(extract(&bytes[..], &dir, &[("buildctl", 2, &digest)]).is_err());
        extract(&bytes[..], &dir, &[("buildctl", 3, &digest)]).unwrap();
        assert!(!dir.join("other").exists());
        assert!(extract(&bytes[..], &dir, &[("buildctl", 3, &digest)]).is_err());
        fs::remove_file(dir.join("buildctl")).unwrap();
        assert!(extract(&bytes[..], &dir, &[("buildctl", 3, "invalid")]).is_err());
        assert_eq!(
            fs::metadata(dir.join("buildctl")).unwrap().mode() & 0o111,
            0
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
