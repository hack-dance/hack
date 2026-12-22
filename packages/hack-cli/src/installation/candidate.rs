//! Version inventory is observational. Retain only PIDs tied to the
//! selected channel's installed binaries. Never print process arguments.
use crate::{launcher, process::Task, saved, settings};
use semver::Version;
use serde_json::Value;
use std::sync::atomic::AtomicUsize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use zeroize::Zeroizing;
const IMAGE_NAMES: [&str; 4] = [
    "hack-cli",
    "hack-cli-compat",
    "hack-native",
    "hack-lifecycle-supervisor",
];

fn version(text: &str) -> Option<Version> {
    let v = Version::parse(text).ok()?;
    let number = v.pre.as_str().strip_prefix("next.")?;
    (v.major == 5
        && v.build.is_empty()
        && !number.is_empty()
        && !number.starts_with('0')
        && number.bytes().all(|b| b.is_ascii_digit()))
    .then_some(v)
}

fn image<'a>(root: &Path, path: &'a Path) -> Option<&'a str> {
    let mut parts = path.strip_prefix(root.join("versions")).ok()?.iter();
    let name = parts.next()?.to_str()?;
    if parts.next()? != "bundle"
        || !IMAGE_NAMES.contains(&parts.next()?.to_str()?)
        || parts.next().is_some()
    {
        return None;
    }
    Some(name)
}

fn observations(root: &Path, table: &str, versions: &mut BTreeMap<Version, Vec<i32>>) -> bool {
    let mut inspected = 0;
    let mut complete = true;
    let Some(prefix) = root.to_str() else {
        return false;
    };
    for row in table.lines() {
        let Some((pid, command)) = row.trim_start().split_once(char::is_whitespace) else {
            continue;
        };
        let Some(pid) = pid.parse::<i32>().ok().filter(|&p| p > 0) else {
            continue;
        };
        let command = command.trim_start();
        let file = if command.contains(prefix) {
            let name = command
                .strip_prefix("/bin/sh ")
                .or_else(|| command.strip_prefix("/bin/bash "))
                .unwrap_or(command);
            let Some(path) = name
                .strip_prefix(prefix)
                .and_then(|s| s.strip_prefix("/versions/"))
            else {
                continue;
            };
            let Some((v, tail)) = path.split_once("/bundle/") else {
                continue;
            };
            let binary = tail.split(' ').next().unwrap_or_default();
            if !IMAGE_NAMES.contains(&binary) {
                continue;
            }
            version(v)
        } else if command.split(' ').next() == Some("dance.hack.hackd") {
            inspected += 1;
            if inspected > 256 {
                complete = false;
                continue;
            }
            let Some(exe) = saved::process_image(pid) else {
                complete = false;
                continue;
            };
            image(root, &exe).and_then(version)
        } else {
            continue;
        };
        if let Some(rows) = file.and_then(|v| versions.get_mut(&v)) {
            rows.push(pid)
        }
    }
    complete
}

fn report(root: &Path, receipt: &Path, signal: &AtomicUsize) -> Option<(bool, String)> {
    let root = root.canonicalize().ok()?;
    let data = settings::read_regular(receipt, 256 * 1024).ok()?;
    let doc: Value = serde_json::from_slice(&data).ok()?;
    let map = doc["installed"].as_object()?;
    if map.len() > 256 {
        return None;
    }
    let mut versions = map
        .keys()
        .map(|v| Some((version(v)?, vec![])))
        .collect::<Option<BTreeMap<_, _>>>()?;
    let selected = match doc.get("selected")? {
        Value::Null => "stable",
        Value::String(s) if map.contains_key(s) => s.as_str(),
        _ => return None,
    };
    const LIMIT: usize = 4 * 1024 * 1024;
    let complete = Task::capture_bounded(
        Command::new("/bin/ps").args(["-axww", "-o", "pid=,args="]),
        &[],
        signal,
        Duration::from_secs(2),
        LIMIT,
        4096,
    )
    .ok()
    .filter(|o| o.status.success() && o.stdout.len() < LIMIT)
    .is_some_and(|o| {
        let table = Zeroizing::new(o.stdout);
        std::str::from_utf8(&table).is_ok_and(|t| observations(&root, t, &mut versions))
    });
    let Some((latest, _)) = versions.last_key_value() else {
        return complete.then(|| (true, "No candidate version installed.".into()));
    };
    let mut groups = vec![];
    for (v, pids) in &versions {
        if pids.is_empty() {
            continue;
        }
        let label = if v == latest && v.to_string() == selected {
            "on"
        } else {
            "still on"
        };
        let count = pids.len();
        let plural = if count == 1 { "" } else { "es" };
        let list = pids
            .iter()
            .map(i32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        groups.push(format!("{count} process{plural} {label} {v} (PIDs {list})"));
    }
    if groups.is_empty() {
        groups.push(
            if complete {
                "no older candidate processes observed"
            } else {
                "running versions are unknown"
            }
            .into(),
        )
    }
    let note = if complete {
        ""
    } else {
        " Some process versions could not be inspected."
    };
    Some((
        complete,
        format!(
            "{latest} installed; selected {selected}; {}.{note} Running processes keep their version until they exit.",
            groups.join("; ")
        ),
    ))
}

pub(crate) fn inspect(exe: &Path, signal: &AtomicUsize) -> Option<(bool, String)> {
    let root = launcher::channel_launcher(exe.parent()?)
        .and_then(|p| Some(p.parent()?.parent()?.to_owned()))
        .or_else(|| Some(PathBuf::from(settings::var("HOME")?).join(".hack-next")))?;
    let path = root.join(".selection.json");
    if !path.exists() {
        return None;
    }
    Some(report(&root, &path, signal).unwrap_or_else(|| {
    (false, "Candidate process versions could not be fully inspected; running versions are unknown.".into())
}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_companion_identifies_its_own_version() {
        let root = Path::new("/channel");
        let v = version("5.0.0-next.39").unwrap();
        let mut versions = BTreeMap::from([(v.clone(), vec![])]);
        let path = root.join("versions/5.0.0-next.39/bundle/hack-cli-compat");
        assert_eq!(image(root, &path), Some("5.0.0-next.39"));
        let table = format!(" 17 {0} daemon run\n 18 {0}-backup\n", path.display());
        assert!(observations(root, &table, &mut versions));
        assert_eq!(versions[&v], [17]);
    }

    #[test]
    fn channel_inventory_requires_the_installed_version_and_exact_program() {
        let root = Path::new("/tmp/test with spaces");
        let mut versions = BTreeMap::from([
            (version("5.0.0-next.11").unwrap(), vec![]),
            (version("5.0.0-next.2").unwrap(), vec![]),
        ]);
        let table = "  42 /tmp/test with spaces/versions/5.0.0-next.2/bundle/hack-cli daemon\n  23 /bin/sh /tmp/test with spaces/versions/5.0.0-next.11/bundle/hack-native\n  12 worker /tmp/test with spaces/versions/5.0.0-next.2/bundle/hack-cli\n 2 /tmp/test with spaces/versions/5.0.0-next.11/bundle/hack-native-backup\n 7 /tmp/test with spaces/versions/5.0.0-next.12/bundle/hack-native\n";
        assert!(observations(root, table, &mut versions));
        let mut rows = versions.values();
        assert_eq!(rows.next().unwrap(), &[42]);
        assert_eq!(rows.next().unwrap(), &[23]);
        for invalid in [
            "4.0.0-next.1",
            "5.0.0",
            "5.0.0-next.0",
            "5.0.0-next.1+meta",
            "5.0.0-next.01",
        ] {
            assert!(version(invalid).is_none())
        }
    }
}
