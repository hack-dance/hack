//! Read a bounded, stable snapshot. Never source configuration or invoke
//! the service manager to find out which DNS inputs are active.
use super::*;
use std::{collections::BTreeMap, fs, os::unix::fs::MetadataExt};

pub(in crate::compose::global) fn read(path: &Path) -> Result<Option<String>, String> {
    if inputs::absent(path) {
        return Ok(None);
    }
    let safe = || {
        format!(
            "Unable to read DNS configuration safely: {}",
            output::label(&path.to_string_lossy())
        )
    };
    let meta = path.symlink_metadata().map_err(|_| safe())?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > 1024 * 1024 {
        return Err("DNS configuration is not a bounded regular file".into());
    }
    let bytes = settings::read_regular(path, 1024 * 1024).map_err(|_| safe())?;
    let after = path.symlink_metadata().map_err(|_| safe())?;
    if (after.dev(), after.ino(), after.nlink()) != (meta.dev(), meta.ino(), 1) {
        return Err("DNS configuration changed during inspection".into());
    }
    String::from_utf8(bytes).map(Some).map_err(|_| safe())
}
fn required(path: &Path) -> Result<String, String> {
    read(path)?.ok_or_else(|| "Required host DNS configuration is missing".to_owned())
}
pub(super) fn directory(path: &Path, configs: bool) -> Result<BTreeMap<String, String>, String> {
    let mut files = BTreeMap::new();
    let mut seen = std::collections::BTreeSet::new();
    let invalid = |_: io::Error| "Unable to inspect host DNS configuration";
    for entry in fs::read_dir(path).map_err(invalid)? {
        let item = entry.map_err(invalid)?;
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| "Invalid DNS configuration filename")?;
        if configs && !name.ends_with(".conf") {
            continue;
        }
        if !item.file_type().map_err(invalid)?.is_file() {
            return Err(format!(
                "DNS configuration entry is not a regular file: {}",
                output::label(&name)
            ));
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err("Native domain DNS plan refused: duplicate directory snapshot path".into());
        }
        if files.len() >= 256 {
            return Err("Native domain DNS plan refused: too many supplied file snapshots".into());
        }
        files.insert(name, required(&item.path())?);
    }
    Ok(files)
}
pub(super) fn brew(signal: &AtomicUsize) -> PathBuf {
    Program::on_path("brew")
        .and_then(|p| {
            Task::inspect(
                process::tool(p.to_str()?).arg("--prefix"),
                signal,
                Duration::from_secs(3),
            )
        })
        .and_then(|raw| String::from_utf8(raw).ok())
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| "/opt/homebrew".into())
}
pub(super) fn dnsmasq(signal: &AtomicUsize) -> Result<Vec<String>, String> {
    const MISSING: &str = "Native DNS activation requires one identifiable dnsmasq process";
    let query = |command: &mut Command| {
        Task::inspect(command, signal, Duration::from_secs(3))
            .and_then(|s| String::from_utf8(s).ok())
            .ok_or(MISSING)
    };
    let ids = query(Command::new("/usr/bin/pgrep").args(["-x", "dnsmasq"]))?;
    let id = ids.trim();
    if id.parse::<u32>().ok().is_none_or(|n| n < 2) {
        return Err(MISSING.into());
    }
    let line = query(Command::new("/bin/ps").args(["-ww", "-p", id, "-o", "command="]))?;
    let args: Vec<_> = line.split_whitespace().map(str::to_owned).collect();
    if line.lines().count() != 1
        || args
            .first()
            .and_then(|s| Path::new(s).file_name())
            .is_none_or(|s| s != "dnsmasq")
    {
        return Err(MISSING.into());
    }
    Ok(args)
}
pub(super) fn custom(
    domain: &str,
    home: &Path,
    signal: &AtomicUsize,
) -> Result<custom::Plan, String> {
    let etc = brew(signal).join("etc");
    let receipt = home.join("native-dns").join(format!("{domain}.json"));
    let snapshot = custom::Snapshot {
        etc: etc.to_str().ok_or("Invalid DNS path")?.into(),
        main: required(&etc.join("dnsmasq.conf"))?,
        includes: directory(&etc.join("dnsmasq.d"), true)?,
        resolvers: directory(Path::new("/etc/resolver"), false)?,
        hosts: required(Path::new("/etc/hosts"))?,
        args: dnsmasq(signal)?,
        receipt: read(&receipt)?
            .map(|s| serde_json::from_str::<Value>(&s))
            .transpose()
            .map_err(|_| "Private native DNS receipt is invalid; refusing to infer ownership")?,
    };
    snapshot
        .plan(domain, receipt.to_str().ok_or("Invalid DNS receipt path")?)
        .map_err(|reason| format!("Native domain DNS plan refused: {reason}"))
}
