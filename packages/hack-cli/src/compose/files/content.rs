//! The shell protocol is byte framed. Only metadata must be valid UTF-8.
//! A preview whose last character crosses the byte limit stops before it.
use super::{
    Error, INVALID, PROTOCOL, Result,
    mounts::{self, Mount},
};
use crate::{
    compose::client::normalized,
    output::{self, stream},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Serialize;
use std::{
    io,
    path::{Path, PathBuf},
    process::ExitCode,
    str,
    sync::atomic::AtomicUsize,
};

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    name: String,
    path: String,
    kind: &'static str,
    source: &'static str,
    host_path: Option<PathBuf>,
    size_bytes: Option<u64>,
    modified_at_ms: i64,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Body {
    List {
        entries: Vec<Entry>,
    },
    File {
        encoding: &'static str,
        content: String,
        truncated: bool,
    },
}

#[derive(Serialize)]
pub(super) struct Report {
    operation: &'static str,
    entry: Entry,
    #[serde(flatten)]
    body: Body,
}

impl Report {
    pub(super) fn show(
        self,
        service: &str,
        json: bool,
        signal: &AtomicUsize,
    ) -> io::Result<ExitCode> {
        if json {
            #[derive(Serialize)]
            struct Data<'a> {
                service: &'a str,
                #[serde(flatten)]
                report: Report,
                schema: &'static str,
            }
            return stream::result(
                Data {
                    service,
                    report: self,
                    schema: "hack.files.v1",
                },
                signal,
            );
        }
        match self.body {
            Body::List { entries } => stream::write(signal, |out| {
                for entry in entries {
                    writeln!(
                        out,
                        "{}\t{}",
                        entry.source,
                        serde_json::to_string(&entry.name)?
                    )?;
                }
                Ok(())
            }),
            Body::File {
                encoding: "utf8",
                content,
                truncated: false,
            } => stream::write(signal, |out| out.write_all(content.as_bytes())),
            Body::File { .. } => Error::Closed(
                "E_USAGE",
                "Use --json to read binary files or the first 64 KiB of large files.",
            )
            .show(false, "files cat", signal),
        }
    }
}

fn field<'a>(bytes: &mut &'a [u8]) -> Result<&'a str> {
    let end = bytes.iter().position(|b| *b == 0).ok_or(INVALID)?;
    let value = str::from_utf8(&bytes[..end]).map_err(|_| INVALID)?;
    *bytes = &bytes[end + 1..];
    Ok(value)
}

fn entry(bytes: &mut &[u8], mounts: &[Mount]) -> Result<Entry> {
    const MAX: u64 = 9_007_199_254_740_991;
    let path = field(bytes)?;
    let mut metadata = field(bytes)?.split(':');
    let mode = u64::from_str_radix(metadata.next().ok_or(INVALID)?, 16).map_err(|_| INVALID)?;
    let size = metadata
        .next()
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or(INVALID)?;
    let modified_at_ms = metadata
        .next()
        .and_then(|v| v.parse::<i64>().ok())
        .and_then(|n| n.checked_mul(1000))
        .ok_or(INVALID)?;
    if !normalized(path)
        || mode > MAX
        || size > MAX
        || modified_at_ms.unsigned_abs() > MAX
        || metadata.next().is_some()
    {
        return Err(INVALID);
    }
    let kind = match mode & 0xf000 {
        0x4000 => "directory",
        0x8000 => "file",
        0xa000 => "symlink",
        _ => "other",
    };
    let (source, host_path) = mounts::source(mounts, path);
    Ok(Entry {
        name: Path::new(path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("/")
            .to_owned(),
        path: path.to_owned(),
        kind,
        source,
        host_path,
        size_bytes: (kind == "file").then_some(size),
        modified_at_ms,
    })
}

fn preview(bytes: &[u8], limit: usize) -> Body {
    let truncated = bytes.len() > limit;
    let prefix = &bytes[..bytes.len().min(limit)];
    let text = if prefix.contains(&0) {
        None
    } else {
        match str::from_utf8(prefix) {
            Ok(text) => Some(text),
            Err(e) if truncated && e.error_len().is_none() => {
                str::from_utf8(&prefix[..e.valid_up_to()]).ok()
            }
            Err(_) => None,
        }
    };
    let (encoding, content) = match text {
        Some(value) => ("utf8", value.to_owned()),
        None => ("base64", STANDARD.encode(prefix)),
    };
    Body::File {
        encoding,
        content,
        truncated,
    }
}

pub(super) fn decode(
    mut bytes: &[u8],
    mounts: &[Mount],
    operation: &'static str,
) -> Result<Report> {
    let root = entry(&mut bytes, mounts)?;
    let body = if operation == "cat" {
        preview(bytes, PROTOCOL.files.preview_bytes)
    } else {
        let mut entries = Vec::new();
        if root.kind == "directory" {
            while !bytes.is_empty() {
                if entries.len() >= PROTOCOL.files.directory_entries {
                    return Err(INVALID);
                }
                entries.push(entry(&mut bytes, mounts)?);
            }
            entries.sort_by(|a, b| output::locale_cmp(&a.name, &b.name));
        } else {
            entries.push(root.clone());
        }
        Body::List { entries }
    };
    Ok(Report {
        operation,
        entry: root,
        body,
    })
}
