//! Share the TypeScript claim format and lock names. A new lock owner
//! never inherits permission to overwrite a record observed by another one.
use super::{Failure, Result, STATE};
use crate::{
    inputs,
    registry_lock::{self, Claim},
    saved::{Directory, Record},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{ffi::CString, io, path::Path, sync::atomic::AtomicUsize, time::Duration};

pub(super) struct Locked<'a> {
    pub dir: &'a Directory,
    claim: Claim<'a>,
}

impl<'a> Locked<'a> {
    pub fn run<T>(
        dir: &Directory,
        name: &str,
        timeout: Duration,
        signal: &AtomicUsize,
        run: impl FnOnce(&Locked<'_>) -> Result<T>,
    ) -> Result<T> {
        let key = CString::new(format!("{name}.lock")).map_err(|_| STATE)?;
        let claim =
            registry_lock::wait::acquire(dir, &key, signal, timeout).map_err(|_| Failure::Lock)?;
        let held = Locked { dir, claim };
        held.check()?;
        let result = run(&held)?;
        held.check()?;
        Ok(result)
    }

    pub fn check(&self) -> Result<()> {
        self.dir
            .check()
            .and_then(|()| self.claim.owns())
            .ok_or(STATE)
    }

    pub fn read(&self, name: &str, limit: usize) -> Result<Slot<'_>> {
        self.check()?;
        let path = self.dir.path().join(name);
        let record = if inputs::absent(&path) {
            None
        } else {
            Some(Record::read(&path, limit).ok_or(STATE)?)
        };
        Ok(Slot {
            held: self,
            name: name.to_owned(),
            record,
            limit,
        })
    }
}

pub(super) struct Slot<'a> {
    held: &'a Locked<'a>,
    name: String,
    record: Option<Record>,
    limit: usize,
}

impl Slot<'_> {
    pub fn text(&self) -> Result<Option<&str>> {
        self.record
            .as_ref()
            .map(|r| {
                std::str::from_utf8(r.contents())
                    .map(str::trim)
                    .map_err(|_| STATE)
            })
            .transpose()
    }
    pub fn parse<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        self.text()?
            .map(|text| serde_json::from_str(text).map_err(|_| STATE))
            .transpose()
    }
    pub fn valid(&self) -> Result<()> {
        self.held.check()?;
        match &self.record {
            Some(r) => r.unchanged().ok_or(STATE),
            None if inputs::absent(&self.held.dir.path().join(&self.name)) => Ok(()),
            None => Err(STATE),
        }
    }
    pub fn json<T: Serialize + ?Sized>(&mut self, doc: &T) -> Result<()> {
        self.write(&serde_json::to_string(doc).map_err(|_| STATE)?)
    }
    pub fn write(&mut self, text: &str) -> Result<()> {
        if text.len() >= self.limit {
            return Err(STATE);
        }
        let bytes = format!("{text}\n");
        self.valid()?;
        let key = CString::new(self.name.as_str()).map_err(|_| STATE)?;
        let dir = self.held.dir;
        dir.publish_secret(&key, bytes.as_bytes(), self.record.is_none(), || {
            self.valid()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
        })
        .map_err(|_| STATE)?;
        dir.sync().map_err(|_| STATE)?;
        let next = Record::read(&dir.path().join(&self.name), self.limit).ok_or(STATE)?;
        if next.contents() != bytes.as_bytes() {
            return Err(STATE);
        }
        self.record = Some(next);
        self.valid()
    }
    pub fn clear(&mut self) -> Result<()> {
        self.valid()?;
        if self.record.is_some() {
            self.held
                .dir
                .unlink(&CString::new(self.name.as_str()).map_err(|_| STATE)?);
            self.held.dir.sync().map_err(|_| STATE)?;
            self.record = None;
            self.valid()?;
        }
        Ok(())
    }
}

pub(super) fn generation(root: &Path, name: &str) -> Result<Option<String>> {
    stamp(root, name, "shutdown-generation")
}
pub(super) fn stamp(root: &Path, name: &str, suffix: &str) -> Result<Option<String>> {
    let path = root.join(".instances").join(format!("{name}.{suffix}"));
    if inputs::absent(&path) {
        return Ok(None);
    }
    let record = Record::read(&path, 128).ok_or(STATE)?;
    let value = std::str::from_utf8(record.contents())
        .map_err(|_| STATE)?
        .trim()
        .to_owned();
    record.unchanged().ok_or(STATE)?;
    Ok(Some(value))
}
