//! Authenticated metadata names the digest. Only a complete, verified
//! inventory can proceed to platform and companion validation.
pub(super) mod archive;
#[cfg(test)]
mod tests;
mod transfer;
use super::release;
use crate::{process, saved::Directory};
use std::{
    env,
    fs::{self, DirBuilder},
    io,
    os::unix::fs::DirBuilderExt,
    sync::atomic::AtomicUsize,
};

#[derive(Debug)]
pub(super) struct Error {
    pub message: String,
    retry: bool,
}
impl Error {
    fn retry(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retry: true,
        }
    }
}
impl From<String> for Error {
    fn from(message: String) -> Self {
        Self {
            message,
            retry: false,
        }
    }
}
impl From<&str> for Error {
    fn from(message: &str) -> Self {
        Self::from(message.to_owned())
    }
}
impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::from(format!("Could not prepare the release ({err})."))
    }
}
type Result<T> = std::result::Result<T, Error>;

fn check(signal: &AtomicUsize) -> Result<()> {
    if process::interrupted_exit(signal).is_some() {
        Err("Update interrupted.".into())
    } else {
        Ok(())
    }
}

struct Temp(Directory);
impl Temp {
    fn new() -> Result<Self> {
        let path = env::temp_dir()
            .canonicalize()?
            .join(format!("hack-update-{}", process::uuid()?));
        DirBuilder::new().mode(0o700).create(&path)?;
        Directory::hold(&path, true)
            .map(Self)
            .ok_or_else(|| Error::from("Could not hold a private download directory."))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        if self.0.check().is_some() {
            let _ = fs::remove_dir(self.0.path());
        }
    }
}

fn fetch(asset: &release::Asset, signal: &AtomicUsize) -> Result<archive::Image> {
    check(signal)?;
    let temp = Temp::new()?;
    let input = transfer::download(asset, &temp.0, signal)?;
    archive::extract(input, &asset.version, &temp.0, signal)
}

mod assets;
pub(super) mod mutagen;
pub(super) use retention::Warning;
mod files;
mod journal;
mod retention;
mod slot;
mod transaction;
mod verify;
pub(super) use files::Stamp;
use std::path::{Path, PathBuf};

struct Request<'a> {
    binary: &'a Path,
    assets: &'a Path,
    version: &'a str,
    signal: &'a AtomicUsize,
    expected: Stamp,
}

pub(super) struct Installed {
    pub binary: files::Verified,
    pub manifest: PathBuf,
    pub warnings: Vec<retention::Warning>,
}

pub(super) fn apply(
    binary: &Path,
    assets: &Path,
    asset: &release::Asset,
    signal: &AtomicUsize,
    expected: Stamp,
) -> Result<Installed> {
    let req = Request {
        binary,
        assets,
        version: &asset.version,
        signal,
        expected,
    };
    let image = fetch(asset, signal)?;
    transaction::publish(&req, image, |_| Ok(()))
}

#[cfg(test)]
mod publication_tests;
