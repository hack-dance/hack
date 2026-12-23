//! One writer, rollback in reverse order and no second installer after
//! a mutation. Retain both trees whenever a name is no longer ours.
use super::{
    Error, Installed, Request, Result,
    archive::Image,
    assets::{self, Tree},
    check,
    files::{self, CHANGED, part},
    journal::Journal,
    retention::{self, Warning},
    slot::Slot,
    verify,
};
use crate::{
    installation::{COMPILER, SUPERVISOR},
    registry_lock::{Claim, wait},
    saved::{Directory, Record},
};
use std::{ffi::CString, sync::atomic::AtomicUsize, time::Duration};

struct Locations<'a> {
    bin: &'a Directory,
    parent: &'a Directory,
    stage: &'a Directory,
    backup: &'a Directory,
    lock: &'a Claim<'a>,
    marker: Record,
}

impl Locations<'_> {
    fn validate(&self) -> Result<()> {
        self.lock.owns().ok_or(CHANGED)?;
        for dir in [self.bin, self.parent, self.stage, self.backup] {
            dir.check().ok_or(CHANGED)?;
        }
        self.marker.unchanged().ok_or(CHANGED)?;
        Ok(())
    }
    fn sync_assets(&self) -> Result<()> {
        self.backup.sync()?;
        self.parent.sync()?;
        Ok(())
    }
    fn sync_bin(&self) -> Result<()> {
        self.stage.sync()?;
        self.bin.sync()?;
        Ok(())
    }
}

struct Publication<'a> {
    dirs: &'a Locations<'a>,
    req: &'a Request<'a>,
    log: Journal<'a>,
    old: Tree,
    next: Tree,
    slots: Vec<Slot>,
    displaced: bool,
    published: bool,
}

impl Publication<'_> {
    fn validate(&self) -> Result<()> {
        check(self.req.signal)?;
        self.dirs.validate()?;
        self.log.valid().ok_or(CHANGED)?;
        Ok(())
    }
    fn commit(
        &mut self,
        mut checkpoint: impl FnMut(&str) -> Result<()>,
    ) -> Result<files::Verified> {
        let req = self.req;
        let dirs = self.dirs;
        let name = part(req.assets)?;
        self.validate()?;
        verify::staged(&self.slots, req.version, req.signal)?;
        checkpoint("staged")?;
        self.validate()?;
        req.expected.verify(req.binary)?;
        for slot in &self.slots {
            slot.verify(req.signal)?;
        }
        self.next
            .verify(&dirs.backup.path().join("new-assets"), req.signal)?;
        self.old.verify(req.assets, req.signal)?;
        if self.old.exists() {
            self.log.save("assets-displaced")?;
            self.validate()?;
            dirs.parent.move_exclusive(&name, dirs.backup, c"assets")?;
            self.displaced = true;
            dirs.sync_assets()?;
            self.old
                .verify(&dirs.backup.path().join("assets"), req.signal)?;
            checkpoint("assets-displaced")?;
        }
        self.validate()?;
        dirs.backup
            .move_exclusive(c"new-assets", dirs.parent, &name)?;
        self.published = true;
        dirs.sync_assets()?;
        self.next.verify(req.assets, req.signal)?;
        self.log.save("assets-published")?;
        checkpoint("assets-published")?;
        for i in 0..self.slots.len() {
            if self.slots[i].next.is_none() {
                continue;
            }
            self.validate()?;
            req.expected.verify(req.binary)?;
            let slot = &mut self.slots[i];
            slot.publish(dirs.bin, dirs.stage, req.signal)?;
            dirs.sync_bin()?;
            checkpoint(match slot.key {
                COMPILER => "compiler-published",
                SUPERVISOR => "supervisor-published",
                "hack-cli-compat" => "compat-published",
                _ => "binary-published",
            })?;
        }
        for slot in &self.slots {
            slot.verify(req.signal)?;
        }
        let cli = self
            .slots
            .last()
            .and_then(|s| s.next.clone())
            .ok_or(CHANGED)?;
        self.next.verify(req.assets, req.signal)?;
        self.validate()?;
        self.log.save("complete")?;
        Ok(cli)
    }

    fn rollback(&mut self) -> Result<()> {
        // Cancellation stops forward progress. It must not abort restoration.
        let signal = AtomicUsize::new(0);
        let dirs = self.dirs;
        let req = self.req;
        dirs.validate()?;
        for slot in self.slots.iter_mut().rev() {
            dirs.validate()?;
            slot.rollback(dirs.bin, dirs.stage)?;
        }
        dirs.sync_bin()?;
        let name = part(req.assets)?;
        if self.published {
            self.next.verify(req.assets, &signal)?;
            if self.displaced {
                self.log.save("assets-displaced")?
            }
            dirs.validate()?;
            dirs.parent
                .move_exclusive(&name, dirs.backup, c"new-assets")?;
            dirs.sync_assets()?;
        }
        if self.displaced {
            self.old
                .verify(&dirs.backup.path().join("assets"), &signal)?;
            dirs.validate()?;
            dirs.backup.move_exclusive(c"assets", dirs.parent, &name)?;
            dirs.sync_assets()?;
            self.old.verify(req.assets, &signal)?;
        }
        Ok(())
    }
}

fn run(
    req: &Request<'_>,
    dirs: &Locations<'_>,
    mut image: Image,
    old: Tree,
    checkpoint: impl FnMut(&str) -> Result<()>,
    retain: &mut bool,
) -> Result<files::Verified> {
    let next = assets::stage(&old, req.assets, dirs.backup, &mut image, req.signal)?;
    let slots = Slot::all(req, dirs.stage, dirs.backup, &mut image)?;
    drop(image);
    let log = Journal::start(req, dirs.backup, old.exists(), &slots)?;
    dirs.sync_assets()?;
    dirs.sync_bin()?;
    let mut tx = Publication {
        dirs,
        req,
        log,
        old,
        next,
        slots,
        displaced: false,
        published: false,
    };
    match tx.commit(checkpoint) {
        Ok(cli) => Ok(cli),
        Err(reason) => {
            if tx.rollback().is_err() {
                *retain = true;
                let _ = tx.log.save("rollback-uncertain");
                // A stage may still contain the only copy of a displaced inode.
                // Withdraw its cleanup marker rather than reclaim it on retry.
                if dirs.marker.unchanged().is_some() {
                    let _ =
                        dirs.stage
                            .move_exclusive(c"stage.json", dirs.stage, c"rollback-uncertain");
                    let _ = dirs.stage.sync();
                }
                return Err(format!("{} Rollback is uncertain. Inspect the backup at {} and staged files at {} before retrying.",reason.message,super::super::visible(&tx.log.path()),super::super::visible(dirs.stage.path())).into());
            }
            Err(reason)
        }
    }
}

pub(super) fn publish(
    req: &Request<'_>,
    image: Image,
    checkpoint: impl FnMut(&str) -> Result<()>,
) -> Result<Installed> {
    check(req.signal)?;
    let bin = files::parent(req.binary)?;
    // Both the CLI and the legacy updater in an extracted release can
    // replace the archive's hack. Serialize them on that same name.
    let archive = crate::launcher::archive_entry(req.binary);
    let mut name = if archive {
        b"hack".to_vec()
    } else {
        part(req.binary)?.into_bytes()
    };
    name.extend_from_slice(b".update.lock");
    let name = CString::new(name).map_err(|_| Error::from(CHANGED))?;
    let lock =
        wait::acquire(&bin, &name, req.signal, Duration::from_secs(10)).map_err(
            |err| match err {
                wait::Error::Timeout { .. } => Error::from(
                    "Another hack update is in progress. Wait for it to finish and retry.",
                ),
                wait::Error::Changed => Error::from(CHANGED),
            },
        )?;
    req.expected.verify(req.binary)?;
    if archive {
        if !super::archive::installed(req.binary) {
            return Err(CHANGED.into());
        }
        if !image.files.contains_key("hack-rust") {
            return Err("Release is missing the Rust CLI for this archive installation; installation unchanged.".into());
        }
    }
    let parent = files::create_parent(req.assets)?;
    if bin
        .path()
        .starts_with(parent.path().join(req.assets.file_name().ok_or(CHANGED)?))
    {
        return Err("The binary directory must be outside the assets directory.".into());
    }
    lock.owns().ok_or(CHANGED)?;
    retention::recover(req, &bin, &parent)?;
    let old = Tree::inspect(req.assets, req.signal)?;
    let mut warnings = retention::reclaim(req, &parent, old.exists())?;
    let backup = files::scratch(&parent, retention::BACKUP)?;
    let mut retain = false;
    let result = (|| {
        let stage = files::scratch(&bin, retention::STAGE)?;
        let result = (|| {
            let marker = stage
                .publish_json(
                    "stage.json",
                    &retention::identity(&stage, req.binary, false)?,
                    4096,
                )
                .ok_or(CHANGED)?;
            let dirs = Locations {
                bin: &bin,
                parent: &parent,
                stage: &stage,
                backup: &backup,
                lock: &lock,
                marker,
            };
            run(req, &dirs, image, old, checkpoint, &mut retain)
        })();
        if !retain && retention::discard(&bin, &stage, false).is_err() {
            warnings.push(Warning {
                dir: stage.path().into(),
                reason: "Failed to reclaim binary stage.".into(),
            });
        }
        result
    })();
    match result {
        Ok(binary) => Ok(Installed {
            binary,
            manifest: backup.path().join("manifest.json"),
            warnings,
        }),
        Err(e) => {
            if !retain {
                let _ = retention::discard(&parent, &backup, true);
            }
            Err(e)
        }
    }
}
