//! Pin both generations before reading. A rename between opens can make
//! both names point to the same inode. Retry the pair, never duplicate it.
use super::Record;
use crate::project;
use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

// Normal generations rotate at 1 MiB. Under contention, unlocked appends
// may exceed that size. Leave exceptionally large logs to the full reader.
const READ_LIMIT: u64 = 4 * 1024 * 1024;

fn open(path: &Path) -> io::Result<Option<File>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let stat = file.metadata()?;
    // SAFETY: getuid takes no arguments and never fails.
    if !stat.is_file() || stat.uid() != unsafe { libc::getuid() } {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(file))
}

fn pair(path: &Path, between: impl FnOnce()) -> io::Result<[Option<File>; 2]> {
    let mut between = Some(between);
    for attempt in 1..=3 {
        let current = open(path)?;
        if let Some(run) = between.take() {
            run();
        }
        let kept = open(&path.with_added_extension("1"))?;
        if let (Some(a), Some(b)) = (&current, &kept) {
            let a = a.metadata()?;
            let b = b.metadata()?;
            if a.dev() == b.dev() && a.ino() == b.ino() {
                if attempt == 3 {
                    return Ok([None, kept]);
                }
                continue;
            }
        }
        return Ok([current, kept]);
    }
    unreachable!()
}

pub(super) fn recent(
    path: &Path,
    limit: usize,
    filter: Option<Option<String>>,
) -> io::Result<Option<Vec<Record>>> {
    let mut entries = Vec::new();
    for file in pair(path, || {})?.into_iter().flatten() {
        let mut bytes = Vec::new();
        file.take(READ_LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > READ_LIMIT {
            return Ok(None);
        }
        // Skip the empty or torn final fragment, including valid JSON
        // without a terminating newline.
        for line in bytes.rsplit(|b| *b == b'\n').skip(1) {
            if line.is_empty() {
                continue;
            }
            let Some(row) = Record::parse(line) else {
                continue;
            };
            if let Some(request) = &filter
                && (request.is_none()
                    || row.project.as_deref().and_then(project::slug).as_ref() != request.as_ref())
            {
                continue;
            }
            // Historical date spellings use Date.parse. Do not reinterpret
            // those, or imprecise floating point values, during migration.
            if OffsetDateTime::parse(&row.ts, &Rfc3339).is_err()
                || row
                    .duration_ms
                    .as_u64()
                    .is_none_or(|n| n > 9_007_199_254_740_991)
            {
                return Ok(None);
            }
            entries.push(row);
            if entries.len() == limit {
                return Ok(Some(entries));
            }
        }
    }
    Ok(Some(entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_rotation_between_opens_retries_with_the_new_current_generation() {
        let root =
            std::env::temp_dir().join(format!("hack-activity-{}-rotate", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let log = root.join(super::super::FILE);
        let kept = log.with_added_extension("1");
        std::fs::write(&kept, "old").unwrap();
        std::fs::write(&log, "middle").unwrap();
        let generations = pair(&log, || {
            std::fs::rename(&log, &kept).unwrap();
            std::fs::write(&log, "new").unwrap();
        })
        .unwrap();
        assert_eq!(
            generations.map(|f| std::io::read_to_string(f.unwrap()).unwrap()),
            ["new", "middle"]
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
