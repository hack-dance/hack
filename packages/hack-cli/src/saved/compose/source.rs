//! Host source paths are relative to the selected checkout. Compose gets
//! long-form binds so a missing source cannot turn into a new directory.
use hack_config_compiler::model::{Access, Mount};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path};

pub(super) fn relative(path: &str) -> bool {
    !path.contains(['\0', '\r', '\n', '\\', ':'])
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

pub(super) fn anchor(root: &Path, source: &str) -> Option<String> {
    let joined = if source == "." {
        root.to_owned()
    } else {
        relative(source).then_some(())?;
        root.join(source)
    };
    let text = joined.to_str()?;
    (root.is_absolute() && !text.contains(['\0', '\r', '\n', '\\'])).then(|| text.to_owned())
}

fn target_valid(target: &str) -> bool {
    !target.contains(['\0', '\r', '\n', '\\'])
        && (target == "/"
            || target
                .strip_prefix('/')
                .is_some_and(|suffix| suffix.split('/').all(|s| !matches!(s, "" | "." | ".."))))
}

pub(crate) fn render(root: &Path, mounts: &[Mount]) -> Option<Vec<Value>> {
    let mut seen = BTreeSet::new();
    mounts
        .iter()
        .map(|m| {
            let Mount::Source {
                source,
                target,
                access,
            } = m
            else {
                return None;
            };
            if !target_valid(target) || !seen.insert(target) {
                return None;
            }
            Some(
                json!({"type":"bind","target":target,"source":anchor(root,source)?,
            "read_only":matches!(access,Access::ReadOnly),"bind":{"create_host_path":false}}),
            )
        })
        .collect()
}

// The reference renderer escapes every dollar before the private document
// is written. Reject interpolation and ensure the exact spelling round trips.
pub(super) fn literal(value: &str) -> Option<String> {
    let decoded = value.replace("$$", "$");
    (decoded.replace('$', "$$") == value).then_some(decoded)
}

pub(super) fn saved_path(root: &Path, value: &str) -> Option<()> {
    let path = literal(value)?;
    let relative = Path::new(&path).strip_prefix(root).ok()?.to_str()?;
    let expected = anchor(root, if relative.is_empty() { "." } else { relative })?;
    (path == expected).then_some(())
}

pub(super) fn compatible(
    root: &Path,
    volumes: Option<&Value>,
    declared: Option<&Value>,
) -> Option<()> {
    let Some(volumes) = volumes else {
        return Some(());
    };
    let mut seen = BTreeSet::new();
    for mount in volumes.as_array()? {
        let fields = mount.as_object()?;
        let source = mount["source"].as_str()?;
        mount["read_only"].as_bool()?;
        match mount["type"].as_str()? {
            "bind" if fields.len() == 5 && mount["bind"] == json!({"create_host_path":false}) => {
                saved_path(root, source)?;
            }
            "volume" if fields.len() == 4 => {
                declared?.as_object()?.get(source)?;
            }
            _ => return None,
        }
        let target = literal(mount["target"].as_str()?)?;
        if !target_valid(&target) || !seen.insert(target) {
            return None;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_sources_only_accept_anchored_literal_paths_and_no_creation() {
        let root = Path::new("/project");
        let row = json!({"type":"bind","source":"/project/dir$$name","target":"/code","read_only":true,"bind":{"create_host_path":false}});
        assert!(compatible(root, Some(&json!([row])), None).is_some());
        assert!(compatible(root, Some(&json!([row, row])), None).is_none());
        for value in [
            "/project/../elsewhere",
            "/project2",
            "/project/dir$name",
            "/project//x",
            "/project/./x",
        ] {
            let mut bad = row.clone();
            bad["source"] = json!(value);
            assert!(compatible(root, Some(&json!([bad])), None).is_none());
        }
        let mut bad = row;
        bad["bind"]["create_host_path"] = json!(true);
        assert!(compatible(root, Some(&json!([bad])), None).is_none());
    }
}
