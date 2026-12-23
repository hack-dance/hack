//! Share the TypeScript writer's lock and JSON format. Re-read while
//! holding the lock and check the same file again immediately at rename.
use super::{CHANGED, Choices, Context, Error, inspect, name, resolve};
use crate::{compose::Exclusion, inputs, registry_lock, saved::Directory};
use std::{io, os::unix::fs::MetadataExt, path::Path, time::Duration};
const UNSAFE: Error = Error::Closed("E_PERMISSION", "Unsafe checkout remote selection path.");
const INVALID: Error = Error::Closed("E_CONFIG_INVALID", "Checkout remote selection is invalid.");

pub(super) fn load(root: &Path) -> Result<(Option<String>, Choices), Error> {
    let folder = root.join(".internal");
    let path = folder.join("use.json");
    if !inputs::absent(&folder) {
        Directory::hold(&folder, false).ok_or(UNSAFE)?;
    }
    if inputs::absent(&path) {
        return Ok((None, Choices::new()));
    }
    let info = path.symlink_metadata().map_err(|_| UNSAFE)?;
    if !info.is_file() || info.nlink() != 1 || info.uid() != unsafe { libc::getuid() } {
        return Err(UNSAFE);
    }
    let raw = inputs::document(&path).flatten().ok_or(UNSAFE)?;
    let saved: Choices = serde_json::from_str(&raw).map_err(|_| INVALID)?;
    if saved.iter().any(|(k, v)| !name(k) || !name(v)) {
        return Err(INVALID);
    }
    Ok((Some(raw), saved))
}

pub(super) fn save(ctx: &Context<'_>, defaults: &Choices, changes: &Choices) -> Result<(), Error> {
    let root = &ctx.project.dir;
    let parent = Directory::hold(root, false).ok_or(UNSAFE)?;
    parent.ensure_child(c".internal").map_err(|_| UNSAFE)?;
    let dir = Directory::hold(&root.join(".internal"), false).ok_or(UNSAFE)?;
    let lock =
        registry_lock::wait::acquire(&dir, c"use.json.lock", ctx.signal, Duration::from_secs(5))
            .map_err(|_| CHANGED)?;
    let (previous, mut saved) = load(root)?;
    saved.extend(changes.clone());
    resolve(&ctx.compose.settings, defaults, &saved, &Choices::new())?;
    let mut bytes = serde_json::to_vec_pretty(&saved).map_err(|_| INVALID)?;
    bytes.push(b'\n');
    let exclude = Exclusion::for_selection(&ctx.project, ctx.signal).ok_or(CHANGED)?;
    let active = inspect::read(ctx)?;
    if !active.stopped() {
        return Err(Error::Closed(
            "E_USAGE",
            "The Compose copy is active. Stop it before saving a remote selection.",
        ));
    }
    let verify = || {
        parent.check()?;
        dir.check()?;
        lock.owns()?;
        ctx.recheck()?;
        active.check(ctx)?;
        (load(root).ok()?.0 == previous).then_some(())
    };
    verify().ok_or(CHANGED)?;
    if let Some(entry) = exclude {
        entry.publish(ctx.signal).map_err(|_| CHANGED)?;
    }
    dir.publish_secret(c"use.json", &bytes, previous.is_none(), || {
        verify().ok_or_else(|| io::ErrorKind::InvalidData.into())
    })
    .map_err(|_| CHANGED)
}
