//! Share the proxy generation and writer lease with global TypeScript
//! commands. Readers must not reuse an address from a prior generation.
use crate::{
    inputs::Prior,
    process::{interrupted_exit, uuid},
    registry_lock,
    saved::Directory,
};
use std::{io, path::Path, sync::atomic::AtomicUsize, time::Duration};

fn changed() -> io::Error {
    io::Error::other("Global proxy configuration changed during the operation.")
}

fn publish(
    directory: &Directory,
    claim: &registry_lock::Claim<'_>,
    before: &Prior,
    settled: bool,
) -> io::Result<Prior> {
    let path = directory.path().join("ingress-generation.json");
    let data = format!("{{\"token\":\"{}\",\"settled\":{settled}}}\n", uuid()?);
    directory.replace(c"ingress-generation.json", data.as_bytes(), || {
        claim.owns().ok_or_else(changed)?;
        if Prior::read(&path).as_ref() != Some(before) {
            return Err(changed());
        }
        Ok(())
    })?;
    directory.sync()?;
    let revision = Prior::read(&path).ok_or_else(changed)?;
    if revision.text.as_ref() != Some(&data) {
        return Err(changed());
    }
    Ok(revision)
}

/// Publish a new settled generation even after a child error. If another
/// writer replaced our claim or generation, leave their evidence untouched.
pub(super) fn run<T>(
    root: &Path,
    signal: &AtomicUsize,
    change: impl FnOnce(&dyn Fn() -> bool) -> io::Result<T>,
) -> io::Result<T> {
    let directory = Directory::hold(root, false).ok_or_else(changed)?;
    let claim = registry_lock::wait::acquire(
        &directory,
        c"ingress-change.lock",
        signal,
        Duration::from_secs(15 * 60),
    )
    .map_err(|_| io::Error::other("Could not acquire the global proxy change lock."))?;
    let path = root.join("ingress-generation.json");
    let before = Prior::read(&path).ok_or_else(changed)?;
    if interrupted_exit(signal).is_some() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let active = publish(&directory, &claim, &before, false)?;
    let current = || {
        directory.check().is_some()
            && claim.owns().is_some()
            && Prior::read(&path).as_ref() == Some(&active)
            && interrupted_exit(signal).is_none()
    };
    let result = change(&current);
    publish(&directory, &claim, &active, true)?;
    result
}
