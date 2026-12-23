//! Decode verified archives into unnamed files, never directly over an
//! installation. No archive member is interpreted as a path by the OS.
use super::{Error, Result, check, transfer::partial};
use crate::saved::Directory;
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufReader, Read, Seek, Write},
    path::Path,
    sync::atomic::AtomicUsize,
};

const LAYOUT: &str = "Unsafe release archive layout; installation unchanged.";
const INVENTORY: &str = "Invalid release checksum inventory; installation unchanged.";
const PAYLOAD: &str = "Release payload checksum mismatch; installation unchanged.";
const MAX_INVENTORY: u64 = 16 * 1024 * 1024;

pub(super) struct Piece {
    pub file: File,
    pub mode: u32,
    pub digest: String,
}

pub(super) struct Image {
    pub files: BTreeMap<String, Piece>,
    pub directories: BTreeMap<String, u32>,
}

fn valid(name: &str) -> bool {
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
        && !name.split('/').any(|s| matches!(s, "" | "." | ".."))
}

pub(super) fn copy(
    from: &mut impl Read,
    to: &mut impl Write,
    signal: &AtomicUsize,
) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 128 * 1024];
    loop {
        check(signal)?;
        let n = match from.read(&mut buffer) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            value => value?,
        };
        if n == 0 {
            break;
        }
        to.write_all(&buffer[..n])?;
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hack_runtime_core::Hex(hash.finalize())))
}

fn inventory(list: &str) -> Result<BTreeMap<&str, &str>> {
    let mut names = BTreeMap::new();
    for line in list.trim().split('\n') {
        let (digest, name) = line.split_once("  ").ok_or(INVENTORY)?;
        if !valid(name)
            || name == "SHA256SUMS"
            || names.insert(name, digest).is_some()
            || digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        {
            return Err(INVENTORY.into());
        }
    }
    if !names.contains_key("hack") {
        return Err("Release checksum inventory omits hack; installation unchanged.".into());
    }
    Ok(names)
}

// The extracted manifest identifies the layout even after a repair, when
// the original digests may be stale. Verify new bytes only from the download.
pub(in crate::update) fn installed(exe: &Path) -> bool {
    fn inspect(exe: &Path) -> Result<bool> {
        if super::files::present(&exe.with_file_name("hack-cli-compat"))?.is_some() {
            return Ok(false);
        }
        let path = exe.with_file_name("SHA256SUMS");
        let stamp = super::Stamp::file(&path)?;
        let mut list = String::new();
        let len = stamp
            .open(&path)?
            .take(MAX_INVENTORY + 1)
            .read_to_string(&mut list)?;
        stamp.verify(&path)?;
        if len as u64 > MAX_INVENTORY {
            return Ok(false);
        }
        let names = inventory(&list)?;
        Ok(names.contains_key("hack-rust") && names.contains_key(crate::installation::SUPERVISOR))
    }
    inspect(exe).unwrap_or(false)
}

fn verify(files: &BTreeMap<String, Piece>, list: &str) -> Result<()> {
    let names = inventory(list)?;
    for (&name, &digest) in &names {
        let file = files
            .get(name)
            .ok_or("Release payload is incomplete; installation unchanged.")?;
        if file.digest != digest {
            return Err(PAYLOAD.into());
        }
    }
    if names.len() != files.len() {
        return Err(PAYLOAD.into());
    }
    Ok(())
}

pub(super) fn extract(
    reader: impl Read,
    version: &str,
    dir: &Directory,
    signal: &AtomicUsize,
) -> Result<Image> {
    let root = format!("hack-{version}-release");
    let mut archive = tar::Archive::new(GzDecoder::new(BufReader::new(reader)));
    let mut files = BTreeMap::new();
    let mut directories = BTreeMap::new();
    let mut list = None;
    for entry in archive.entries().map_err(|_| Error::from(LAYOUT))? {
        check(signal)?;
        let mut entry = entry.map_err(|_| Error::from(LAYOUT))?;
        let path = entry.path_bytes();
        let path = std::str::from_utf8(&path).map_err(|_| Error::from(LAYOUT))?;
        let kind = entry.header().entry_type();
        let mode = entry.header().mode()? & 0o777;
        let path = if kind.is_dir() {
            path.strip_suffix('/').unwrap_or(path)
        } else {
            path
        };
        if !valid(path) {
            return Err(LAYOUT.into());
        }
        if path == root && kind.is_dir() {
            continue;
        }
        let name = path
            .strip_prefix(&root)
            .and_then(|s| s.strip_prefix('/'))
            .ok_or(LAYOUT)?
            .to_owned();
        if kind.is_dir() {
            if directories.insert(name, mode).is_some() {
                return Err(LAYOUT.into());
            }
        } else if !kind.is_file() {
            return Err(LAYOUT.into());
        } else if name == "SHA256SUMS" {
            if list.is_some() || entry.size() > MAX_INVENTORY {
                return Err(INVENTORY.into());
            }
            let mut body = String::new();
            entry
                .read_to_string(&mut body)
                .map_err(|_| Error::from(INVENTORY))?;
            list = Some(body);
        } else {
            let mut file = partial(dir)?;
            let digest = copy(&mut entry, &mut file, signal)?;
            if file.metadata()?.len() != entry.size() {
                return Err(PAYLOAD.into());
            }
            file.rewind()?;
            if files.insert(name, Piece { file, mode, digest }).is_some() {
                return Err(LAYOUT.into());
            }
        }
    }
    // Consume the gzip trailer and validate its CRC before allowing a probe.
    let mut decoder = archive.into_inner();
    copy(&mut decoder, &mut io::sink(), signal)?;
    for name in files.keys().chain(directories.keys()) {
        if name.split('/').next() == Some("SHA256SUMS")
            || name
                .match_indices('/')
                .any(|(i, _)| files.contains_key(&name[..i]))
            || (files.contains_key(name) && directories.contains_key(name))
        {
            return Err(LAYOUT.into());
        }
    }
    verify(&files, &list.ok_or(INVENTORY)?)?;
    Ok(Image { files, directories })
}
