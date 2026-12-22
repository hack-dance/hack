//! Preserve the directory and meta identities through projection. Never follow
//! links in a private journal or wait for a writer on a substituted FIFO.
use super::{
    Journal,
    format::{Event, FRAME, RECORD},
};
use crate::{
    inputs, registry_lock,
    saved::{Directory, Record},
};
use serde_json::Value;
use std::{
    ffi::CString,
    fs::File,
    io::{self, BufRead, BufReader, Read},
    os::unix::fs::{FileExt, MetadataExt},
    path::Path,
};

pub(super) fn open(dir: &Directory, name: &str, flags: i32) -> io::Result<File> {
    dir.check().ok_or(io::ErrorKind::PermissionDenied)?;
    let leaf = CString::new(name)?;
    let file = dir.file(&leaf, flags)?;
    let info = file.metadata()?;
    if info.mode() & 0o777 != 0o600 || !dir.names(&leaf, &info) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

pub(super) fn entry(path: &Path, dir: &Directory) -> Option<Option<Record>> {
    dir.check()?;
    if inputs::absent(path) {
        return Some(None);
    }
    let file = Record::read(path, RECORD)?;
    dir.check()?;
    Some(Some(file))
}

impl Journal {
    pub(super) fn named(&self) -> io::Result<()> {
        self.store
            .check()
            .and_then(|()| self.dir.check())
            .and_then(|()| self.record.unchanged())
            .ok_or(io::ErrorKind::PermissionDenied.into())
    }

    pub(super) fn current(&self) -> io::Result<()> {
        self.named()?;
        inputs::absent(&self.path.join("expired.json"))
            .then_some(())
            .ok_or(io::ErrorKind::PermissionDenied.into())
    }
    pub(super) fn events(&self) -> io::Result<Vec<Event>> {
        self.current()?;
        let file = match open(&self.dir, "events.jsonl", libc::O_RDONLY) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let size = file.metadata()?.len();
        // A v1 writer emits at most 65536 ranges across both streams.
        // Bound the aggregate allocation as well as individual records.
        if size > 128 * 1024 * 1024 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut source = BufReader::new((&file).take(size));
        let mut events = Vec::new();
        let mut line = Vec::new();
        loop {
            line.clear();
            let count = (&mut source)
                .take(RECORD as u64 + 2)
                .read_until(b'\n', &mut line)?;
            if count > RECORD + 1 || events.len() > 262144 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if !line.ends_with(b"\n") {
                break;
            }
            if let Some(event) = Event::parse(&self.meta, &line) {
                events.push(event)
            }
        }
        let latest = self.path.join("events.jsonl").symlink_metadata()?;
        if !registry_lock::same(&latest, &file.metadata()?) || latest.len() < size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.current()?;
        Ok(events)
    }

    fn text(
        &self,
        event: &Event,
        stream: &str,
        start: u64,
        len: u64,
    ) -> Result<String, &'static str> {
        if event.field("unsupervised") == &Value::Bool(true) && self.meta.redaction.values > 0 {
            return Err("redaction_unavailable");
        }
        if len > FRAME as u64 {
            return Err("unavailable");
        }
        let file = open(&self.dir, stream, libc::O_RDONLY).map_err(|_| "unavailable")?;
        let mut bytes = vec![0; len as usize];
        file.read_exact_at(&mut bytes, start)
            .map_err(|_| "unavailable")?;
        self.current().map_err(|_| "unavailable")?;
        let data = std::str::from_utf8(&bytes).map_err(|_| "not_utf8")?;
        Ok(data.strip_prefix('\u{feff}').unwrap_or(data).into())
    }
    pub(super) fn project(&self, event: &mut Event) -> u64 {
        if event.kind != "command.output" {
            return 0;
        }
        // The journal authorizes a range, never inline output.
        event.payload.shift_remove("text");
        let Some((stream, start, len)) = event.range() else {
            return 0;
        };
        match self.text(event, stream, start, len) {
            Ok(text) => {
                event.payload.insert("text".into(), text.into());
                len
            }
            Err(reason) => {
                event.payload.insert("withheld".into(), reason.into());
                0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn journal_creation_never_replaces_a_winner_or_accepts_a_second_name() {
        let (_base, _, path) = crate::saved::direct::tests::fixture();
        let dir = Directory::hold(&path, true).unwrap();
        let target = path.join("child.json");
        let error = dir
            .create_record(c"child.json", b"late", || {
                dir.create_record(c"child.json", b"first", || Ok(()))
            })
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        let record = entry(&target, &dir).unwrap().unwrap();
        assert_eq!(record.contents(), b"first");
        assert_eq!(record.observed().nlink(), 1);
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
        fs::hard_link(&target, path.join("other")).unwrap();
        assert!(entry(&target, &dir).is_none());
        assert!(record.unchanged().is_none());
    }

    #[test]
    fn a_second_name_for_the_staged_record_prevents_publication() {
        let (_base, _, path) = crate::saved::direct::tests::fixture();
        let dir = Directory::hold(&path, true).unwrap();
        let result = dir.create_record(c"owner.json", b"owner", || {
            let stage = fs::read_dir(&path)?.next().unwrap()?.path();
            fs::hard_link(stage, path.join("other"))
        });
        assert!(result.is_err());
        assert!(inputs::absent(&path.join("owner.json")));
        assert_eq!(fs::read_dir(&path).unwrap().count(), 1);
    }
}
