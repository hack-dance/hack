//! Preserve a configured or existing Mutagen. Otherwise use the bundled
//! archive or its pinned upstream equivalent without invoking tar or chmod.
use super::{Error, Result, Stamp, Temp, archive, check, files, release::Asset, transfer};
use crate::{host::Program, process, saved::Directory, settings};
use flate2::read::GzDecoder;
use serde::Serialize;
use std::{
    ffi::CString,
    fs::{File, Permissions},
    io::{self, Seek},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};

const VERSION: &str = "0.18.1";
const AGENTS: &str = "mutagen-agents.tar.gz";
const MISMATCH: &str =
    "checksum-mismatch: Mutagen archive does not match its pinned release checksum.";

#[derive(Serialize)]
pub(in crate::update) struct Provision {
    available: bool,
    installed: bool,
    path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

fn artifact() -> Option<Asset> {
    let (target, sha) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "x86_64") => (
            "darwin_amd64",
            "7d06f7d8fcfe90bc7e55cc834a2f2f20c2e0af9ea9bc35911fc4341ad56a9bbf",
        ),
        ("macos", "aarch64") => (
            "darwin_arm64",
            "6f810416d9e5fc4fd5e18431146f8b3c5a2056ba5a24f76c1e66da86eb3257e2",
        ),
        ("linux", "x86_64") => (
            "linux_amd64",
            "7735286c778cc438418209f24d03a64f3a0151c8065ef0fe079cfaf093af6f8f",
        ),
        ("linux", "aarch64") => (
            "linux_arm64",
            "bcba735aebf8cbc11da9b3742118a665599ac697fa06bc5751cac8dcd540db8a",
        ),
        _ => return None,
    };
    let name = format!("mutagen_{target}_v{VERSION}.tar.gz");
    Some(Asset {
        url: format!("https://github.com/mutagen-io/mutagen/releases/download/v{VERSION}/{name}"),
        name,
        version: VERSION.into(),
        sha256: Some(sha.into()),
    })
}

fn payload(
    asset: &Asset,
    home: &Path,
    assets: &Path,
    temp: &Directory,
    signal: &AtomicUsize,
) -> Result<File> {
    for base in [assets.to_owned(), home.join("assets")] {
        for path in [
            base.join(&asset.name),
            base.join("binaries/mutagen").join(&asset.name),
        ] {
            if files::present(&path)?.is_none() {
                continue;
            }
            let mut source = Stamp::file(&path)?.open(&path)?;
            let mut copy = transfer::partial(temp)?;
            if archive::copy(&mut source, &mut copy, signal)? != asset.digest()? {
                return Err(MISMATCH.into());
            }
            copy.rewind()?;
            return Ok(copy);
        }
    }
    transfer::download(asset, temp, signal).map_err(|e| {
        if e.message.contains("checksum mismatch") {
            MISMATCH.into()
        } else {
            Error::from("download-failed: Failed to download Mutagen.")
        }
    })
}

fn unpack(file: File, temp: &Directory, signal: &AtomicUsize) -> Result<(File, File)> {
    let mut archive = tar::Archive::new(GzDecoder::new(file));
    let (mut bin, mut bundle) = (None, None);
    for entry in archive.entries()? {
        check(signal)?;
        let mut e = entry?;
        let slot = match e.path()?.as_ref() {
            p if p == Path::new("mutagen") => &mut bin,
            p if p == Path::new(AGENTS) => &mut bundle,
            _ => continue,
        };
        if slot.is_some() || !e.header().entry_type().is_file() {
            return Err(MISMATCH.into());
        }
        let mut file = transfer::partial(temp)?;
        archive::copy(&mut e, &mut file, signal)?;
        if file.metadata()?.len() != e.size() {
            return Err(MISMATCH.into());
        }
        file.rewind()?;
        *slot = Some(file);
    }
    Ok((bin.ok_or(MISMATCH)?, bundle.ok_or(MISMATCH)?))
}

fn publish(path: &Path, mut file: File, mode: u32, signal: &AtomicUsize) -> Result<()> {
    let dir = files::create_parent(path)?;
    if files::present(path)?.is_some() {
        let mut current = Stamp::file(path)?.open(path)?;
        if archive::copy(&mut current, &mut io::sink(), signal)?
            == archive::copy(&mut file, &mut io::sink(), signal)?
        {
            return Ok(());
        }
        return Err("failed: Existing Mutagen file differs from its pinned release.".into());
    }
    let name = files::part(path)?;
    let stage = CString::new(process::uuid()?).map_err(|_| Error::from(MISMATCH))?;
    let mut pending = dir.file(&stage, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
    let result = (|| {
        archive::copy(&mut file, &mut pending, signal)?;
        pending.set_permissions(Permissions::from_mode(mode))?;
        pending.sync_all()?;
        check(signal)?;
        dir.publish_exclusive(&stage, &name, &pending)?;
        dir.sync()?;
        Ok(())
    })();
    if dir.names(&stage, &pending.metadata()?) {
        dir.unlink(&stage)
    }
    result
}

fn ensure(home: &Path, assets: &Path, signal: &AtomicUsize) -> Result<PathBuf> {
    check(signal)?;
    if settings::var("HACK_MUTAGEN_VERSION").is_none_or(|v| !v.is_empty() && v != VERSION) {
        return Err(
            "unpinned-version: HACK_MUTAGEN_VERSION has no release checksum pinned by Hack.".into(),
        );
    }
    let asset = artifact().ok_or("unsupported-platform")?;
    let temp = Temp::new()?;
    let file = payload(&asset, home, assets, &temp.0, signal)?;
    let (bin, bundle) = unpack(file, &temp.0, signal)?;
    let path = home.join("bin/mutagen");
    publish(&home.join("libexec").join(AGENTS), bundle, 0o644, signal)?;
    publish(&path, bin, 0o755, signal)?;
    Ok(path)
}
fn existing(home: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = settings::var("HACK_MUTAGEN_PATH").filter(|s| !s.is_empty()) {
        return Some(path.into());
    }
    home.map(|h| h.join("bin/mutagen"))
        .filter(|p| p.exists())
        .or_else(|| Program::on_path("mutagen"))
}
/// A global install asks for the managed package, including the agent
/// archive. A command on PATH is only a fallback if provisioning failed.
pub(crate) fn global_install(
    home: &Path,
    signal: &AtomicUsize,
) -> std::result::Result<&'static str, String> {
    if home.join("bin/mutagen").is_file() && home.join("libexec").join(AGENTS).is_file() {
        return Ok("mutagen already installed");
    }
    let dir = settings::var("HACK_ASSETS_DIR").unwrap_or_default();
    let assets = if dir.is_empty() {
        home.join("assets")
    } else {
        PathBuf::from(dir)
    };
    match ensure(home, &assets, signal) {
        Ok(_) => Ok("Installed managed mutagen"),
        Err(_) if existing(Some(home)).is_some() => Ok("mutagen available on PATH"),
        Err(e) => Err(e.message),
    }
}

pub(in crate::update) fn provision(assets: &Path, signal: &AtomicUsize) -> Provision {
    let home = settings::home();
    if let Some(path) = existing(home.as_deref()) {
        return Provision {
            available: true,
            installed: false,
            path: Some(path),
            warning: None,
        };
    }
    match home
        .as_deref()
        .ok_or_else(|| Error::from("home-not-set"))
        .and_then(|home| ensure(home, assets, signal))
    {
        Ok(path) => Provision {
            available: true,
            installed: true,
            path: Some(path),
            warning: None,
        },
        Err(e) => {
            let path = existing(home.as_deref());
            Provision {
                available: path.is_some(),
                installed: false,
                path,
                warning: Some(e.message),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bad_local_payload_does_not_fall_through_to_the_network_or_install() {
        let temp = Temp::new().unwrap();
        let asset = artifact().unwrap();
        let path = temp.0.path().join(&asset.name);
        std::fs::write(&path, b"bad bytes").unwrap();
        let result = payload(
            &asset,
            temp.0.path(),
            temp.0.path(),
            &temp.0,
            &AtomicUsize::new(0),
        );
        assert_eq!(result.unwrap_err().message, MISMATCH);
        std::fs::remove_file(path).unwrap();
        assert_eq!(temp.0.path().read_dir().unwrap().count(), 0);
    }
}
