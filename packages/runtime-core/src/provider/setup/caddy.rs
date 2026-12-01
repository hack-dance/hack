//! The host HTTPS listener. Both the release archive and the one executable
//! extracted from it are pinned. Existing installations are never replaced.
use super::{
    Candidate, CandidateError, FilePin, FileResult, Pins, download, download_directory, state,
};
use flate2::read::GzDecoder;
use serde::Deserialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

#[derive(Deserialize)]
pub(super) struct Pin {
    #[serde(flatten)]
    pub archive: FilePin,
    version: String,
    binary_sha256: String,
    binary_bytes: u64,
}

pub(super) fn pin() -> Result<Pin, CandidateError> {
    let pins: Pins = serde_json::from_str(include_str!("../../../provider-pins.json"))
        .map_err(|_| CandidateError::new("setup_pin_invalid", "Invalid compiled Caddy pin."))?;
    download::validate_pin(&pins.caddy.archive)?;
    Ok(pins.caddy)
}

fn executable_pin(pin: &Pin) -> FilePin {
    FilePin {
        archive_sha256: pin.binary_sha256.clone(),
        size_bytes: pin.binary_bytes,
        max_bytes: pin.binary_bytes,
        ..pin.archive.clone()
    }
}

fn extract(archive: File, target: &mut File, size: u64) -> Result<(), CandidateError> {
    for entry in tar::Archive::new(GzDecoder::new(archive))
        .entries()
        .map_err(state::io)?
    {
        let mut entry = entry.map_err(state::io)?;
        if entry.path().map_err(state::io)?.as_ref() == Path::new("caddy")
            && entry.header().entry_type().is_file()
            && entry.size() == size
        {
            std::io::copy(&mut entry.by_ref().take(size), target).map_err(state::io)?;
            target.flush().map_err(state::io)?;
            return Ok(());
        }
    }
    Err(CandidateError::new(
        "setup_caddy_invalid",
        "Pinned Caddy executable missing from archive.",
    ))
}

pub(super) fn install(candidate: &Candidate) -> Result<Option<FileResult>, CandidateError> {
    install_pin(candidate, &pin()?)
}

fn install_pin(candidate: &Candidate, pin: &Pin) -> Result<Option<FileResult>, CandidateError> {
    let _lock = state::Lock::acquire(&candidate.state_root.join("setup"))?;
    let providers = candidate.state_root.join("providers");
    state::check_private_directory(&providers)?;
    let target = providers.join(format!("caddy-{}", pin.version));
    let executable = executable_pin(pin);
    match fs::symlink_metadata(&target) {
        Ok(info) => {
            download::verify_file(&target, &executable)?;
            if info.permissions().mode() & 0o100 == 0 {
                return Err(CandidateError::new(
                    "setup_caddy_invalid",
                    "Prepared Caddy is not executable.",
                ));
            }
            return Ok(None);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(state::io(e)),
    }
    let cache = download_directory(candidate);
    state::private_directory(&cache)?;
    let result = download::acquire(&download::client()?, &cache, &pin.archive)?;
    let archive = File::open(cache.join(pin.archive.name()?)).map_err(state::io)?;
    // Only the setup lock holder uses this private staging name. A retry can
    // discard a partial copy, while the final path is published only when complete.
    let temp = cache.join(format!("caddy-{}.installing", pin.version));
    match fs::remove_file(&temp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(state::io(e)),
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&temp)
        .map_err(state::io)?;
    extract(archive, &mut file, pin.binary_bytes)?;
    file.sync_all().map_err(state::io)?;
    download::verify_file(&temp, &executable)?;
    fs::rename(&temp, &target).map_err(state::io)?;
    File::open(&providers)
        .and_then(|dir| dir.sync_all())
        .map_err(state::io)?;
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Hex;
    use flate2::{Compression, write::GzEncoder};
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn pinned_install_rejects_bad_extraction_reuses_and_preserves_existing_file() {
        let root = super::super::tests::Fixture::new();
        let candidate = Candidate::discover(&root.0).unwrap();
        let providers = candidate.state_root.join("providers");
        let cache = download_directory(&candidate);
        state::private_directory(&providers).unwrap();
        state::private_directory(&cache).unwrap();
        let content = b"synthetic executable";
        let mut archive = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o755);
        archive
            .append_data(&mut header, "caddy", content.as_slice())
            .unwrap();
        let bytes = archive.into_inner().unwrap().finish().unwrap();
        let mut pin = pin().unwrap();
        pin.archive.size_bytes = bytes.len() as u64;
        pin.archive.archive_sha256 = format!("{:x}", Hex(Sha256::digest(&bytes)));
        pin.binary_bytes = content.len() as u64;
        let cached = cache.join(pin.archive.name().unwrap());
        fs::write(&cached, bytes).unwrap();
        fs::set_permissions(&cached, fs::Permissions::from_mode(0o600)).unwrap();
        let target = providers.join(format!("caddy-{}", pin.version));
        assert_eq!(
            install_pin(&candidate, &pin).err().unwrap().code,
            "setup_hash_mismatch"
        );
        assert!(!target.exists());
        pin.binary_sha256 = format!("{:x}", Hex(Sha256::digest(content)));
        assert!(install_pin(&candidate, &pin).unwrap().is_some());
        assert_eq!(fs::read(&target).unwrap(), content);
        let info = fs::metadata(&target).unwrap();
        assert_eq!(info.mode() & 0o777, 0o700);
        assert!(install_pin(&candidate, &pin).unwrap().is_none());
        assert_eq!(fs::metadata(&target).unwrap().ino(), info.ino());
        fs::write(&target, b"modified").unwrap();
        assert!(install_pin(&candidate, &pin).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"modified");
    }
}
