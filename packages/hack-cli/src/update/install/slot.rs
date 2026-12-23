//! The stage and installed entry live on the same volume. Exchange with
//! a present name so rollback has the original inode even if copying
//! from the (possibly different) backup volume later becomes impossible.
use super::{
    Request, Result,
    archive::Image,
    files::{self, CHANGED, Stamp, Verified, part, present},
};
use crate::{
    installation::{COMPILER, SUPERVISOR},
    saved::Directory,
};
use std::{path::PathBuf, sync::atomic::AtomicUsize};

pub(super) struct Slot {
    pub key: &'static str,
    pub target: PathBuf,
    pub stage: PathBuf,
    pub previous: Option<Verified>,
    pub next: Option<Verified>,
    pub moved: bool,
}

impl Slot {
    fn prepare(
        key: &'static str,
        src: &str,
        req: &Request<'_>,
        stage: &Directory,
        backup: &Directory,
        image: &mut Image,
    ) -> Result<Self> {
        // The stage and backup always use installed names. The destination
        // must match the pair the launcher will resolve after publication.
        let target = match key {
            "hack" => req.binary.to_owned(),
            "hack-cli-compat" => crate::launcher::companion(req.binary),
            _ => req.binary.with_file_name(key),
        };
        let name = part(std::path::Path::new(key))?;
        let previous = if present(&target)?.is_some() {
            let stamp = Stamp::file(&target)?;
            let old = files::put(
                backup,
                &name,
                &mut stamp.open(&target)?,
                stamp.mode(),
                req.signal,
            )?;
            stamp.verify(&target)?;
            Some(Verified {
                stamp,
                digest: old.digest,
            })
        } else {
            None
        };
        let next = match image.files.get_mut(src) {
            Some(piece) => {
                let written = files::put(stage, &name, &mut piece.file, 0o755, req.signal)?;
                if written.digest != piece.digest {
                    return Err(CHANGED.into());
                }
                Some(written)
            }
            None => None,
        };
        Ok(Self {
            key,
            target,
            stage: stage.path().join(key),
            previous,
            next,
            moved: false,
        })
    }

    pub fn all(
        req: &Request<'_>,
        stage: &Directory,
        backup: &Directory,
        image: &mut Image,
    ) -> Result<Vec<Self>> {
        let split = image.files.contains_key("hack-rust");
        let mut inputs = vec![(COMPILER, COMPILER), (SUPERVISOR, SUPERVISOR)];
        if split {
            inputs.push(("hack-cli-compat", "hack"))
        }
        inputs.push(("hack", if split { "hack-rust" } else { "hack" }));
        inputs
            .into_iter()
            .map(|(name, src)| Self::prepare(name, src, req, stage, backup, image))
            .collect()
    }

    pub fn verify(&self, signal: &AtomicUsize) -> Result<()> {
        if let Some(next) = &self.next {
            next.verify(
                if self.moved {
                    &self.target
                } else {
                    &self.stage
                },
                signal,
            )?;
        }
        let old = if self.moved {
            &self.stage
        } else {
            &self.target
        };
        if let Some(previous) = &self.previous {
            previous.verify(old, signal)?;
        } else if present(old)?.is_some() {
            return Err(CHANGED.into());
        }
        Ok(())
    }
    pub fn publish(
        &mut self,
        bin: &Directory,
        stage: &Directory,
        signal: &AtomicUsize,
    ) -> Result<()> {
        if self.next.is_none() {
            return Ok(());
        }
        self.verify(signal)?;
        let (from, to) = (part(&self.stage)?, part(&self.target)?);
        if self.previous.is_some() {
            stage.exchange(&from, bin, &to)?
        } else {
            stage.move_exclusive(&from, bin, &to)?
        }
        self.moved = true;
        self.verify(signal)
    }
    pub fn rollback(&mut self, bin: &Directory, stage: &Directory) -> Result<()> {
        if !self.moved {
            return Ok(());
        }
        let signal = AtomicUsize::new(0);
        self.verify(&signal)?;
        let (from, to) = (part(&self.target)?, part(&self.stage)?);
        if self.previous.is_some() {
            bin.exchange(&from, stage, &to)?
        } else {
            bin.move_exclusive(&from, stage, &to)?
        }
        self.moved = false;
        self.verify(&signal)
    }
}
