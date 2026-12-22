//! Durably publish the existing v1 manifest before displacing any
//! assets. Its paths and SHA-256 fields are also read by older CLIs.
use super::{Request, Result, files::CHANGED, retention, slot::Slot};
use crate::{
    installation::{COMPILER, SUPERVISOR},
    output,
    saved::{Directory, Record},
};
use serde_json::{Value, json};
use std::{io, path::PathBuf};

pub(super) struct Journal<'a> {
    dir: &'a Directory,
    raw: Value,
    record: Option<Record>,
}
impl<'a> Journal<'a> {
    pub fn start(req: &Request<'_>, dir: &'a Directory, old: bool, slots: &[Slot]) -> Result<Self> {
        let mut raw = retention::identity(dir, req.binary, true)?;
        raw["version"] = json!(req.version);
        raw["createdAt"] = json!(output::now());
        raw["completedAt"] = Value::Null;
        raw["assets"] = json!(req.assets);
        raw["previousAssets"] = json!(old.then(|| dir.path().join("assets")));
        for (key, title, field) in [
            ("hack", "Binary", "binary"),
            (COMPILER, "Compiler", "compiler"),
            (SUPERVISOR, "Supervisor", "supervisor"),
            ("hack-cli-compat", "Compat", "compat"),
        ] {
            let slot = slots.iter().find(|s| s.key == key);
            let previous = slot.and_then(|s| s.previous.as_ref());
            let next = slot.and_then(|s| s.next.as_ref());
            let name = if key == "hack" { "" } else { title };
            if key != "hack" {
                raw[field] = json!(slot.filter(|s| s.next.is_some()).map(|s| &s.target))
            }
            raw[format!("previous{title}")] = json!(previous.map(|_| dir.path().join(key)));
            raw[format!("previous{name}Sha256")] = json!(previous.map(|f| &f.digest));
            raw[format!("installed{name}Sha256")] = json!(next.map(|f| &f.digest));
        }
        let mut log = Self {
            dir,
            raw,
            record: None,
        };
        log.save("staging")?;
        Ok(log)
    }
    pub fn path(&self) -> PathBuf {
        self.dir.path().join("manifest.json")
    }
    pub fn valid(&self) -> Option<()> {
        self.dir.check()?;
        self.record.as_ref()?.unchanged()
    }
    pub fn save(&mut self, status: &str) -> Result<()> {
        self.raw["status"] = json!(status);
        self.raw["completedAt"] = json!((status == "complete").then(output::now));
        let bytes = format!("{:#}\n", self.raw);
        if bytes.len() > 65536 {
            return Err(CHANGED.into());
        }
        self.dir.publish_secret(
            c"manifest.json",
            bytes.as_bytes(),
            self.record.is_none(),
            || {
                if self.record.is_some() && self.valid().is_none() {
                    return Err(io::Error::other(CHANGED));
                }
                Ok(())
            },
        )?;
        let record = Record::read(&self.path(), 65536).ok_or(CHANGED)?;
        if record.contents() != bytes.as_bytes() {
            return Err(CHANGED.into());
        }
        self.record = Some(record);
        self.dir.sync()?;
        Ok(())
    }
}
