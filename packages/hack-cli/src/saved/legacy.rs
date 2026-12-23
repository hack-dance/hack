//! The run store has three legacy layouts and one current layout.
//! A partial selector set must never be interpreted as a new mapping.
use super::{Directory, Record};
use crate::project::Project;
use regex_automata::meta::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;
use std::{os::unix::fs::MetadataExt, path::Path};

static PROFILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_+=,.@-]{1,128}$").unwrap());
static REGION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z]{2}(?:-[a-z]+)+-[0-9]+$").unwrap());
static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9]+(?:-[a-z0-9]+)*$").unwrap());

fn aws(value: &Value) -> bool {
    if value.is_null() {
        return true;
    }
    let Some(map) = value.as_object() else {
        return false;
    };
    map.keys()
        .all(|k| matches!(k.as_str(), "profile" | "region"))
        && value["profile"]
            .as_str()
            .is_some_and(|name| PROFILE.is_match(name))
        && map.get("region").is_none_or(|v| {
            v.as_str()
                .is_some_and(|s| s.len() <= 64 && REGION.is_match(s))
        })
}
fn profiles(v: &Value) -> Option<()> {
    let rows = v.as_array()?;
    if rows.len() > 64 {
        return None;
    }
    let mut last = None;
    for row in rows {
        let name = row.as_str()?;
        if name.is_empty()
            || name.len() > 256
            || name.bytes().any(|c| c.is_ascii_control())
            || last.is_some_and(|s: &str| s.encode_utf16().cmp(name.encode_utf16()).is_ge())
        {
            return None;
        }
        last = Some(name);
    }
    Some(())
}

fn selectors(v: &Value) -> bool {
    let Some(obj) = v.as_object() else {
        return false;
    };
    let core = ["namespace", "owner", "planId", "run"];
    let required = ["aws", "effectiveEnvName", "profiles"];
    let flags = [
        "baseOnlyEnvironment",
        "detached",
        "runtimeMetadata",
        "unmanagedEnvironment",
    ];
    if !core.iter().all(|k| obj.contains_key(*k))
        || obj.keys().any(|k| {
            !(core.contains(&k.as_str())
                || required.contains(&k.as_str())
                || flags.contains(&k.as_str())
                || k == "gcloud")
        })
        || flags.iter().any(|k| obj.get(*k).is_some_and(|v| v != true))
    {
        return false;
    }
    let complete = required.iter().all(|k| obj.contains_key(*k));
    if !complete
        && (flags.iter().any(|k| obj.contains_key(*k))
            || obj.contains_key("gcloud")
            || obj.contains_key("profiles")
            || obj.contains_key("aws") && !obj.contains_key("effectiveEnvName"))
    {
        return false;
    }
    let base = v["baseOnlyEnvironment"] == true;
    let unmanaged = v["unmanagedEnvironment"] == true;
    if (base && unmanaged) || ((base || unmanaged) && !v["effectiveEnvName"].is_string()) {
        return false;
    }
    if let Some(value) = obj.get("effectiveEnvName")
        && !value.is_null()
        && !value
            .as_str()
            .is_some_and(|s| s.len() <= 128 && NAME.is_match(s))
    {
        return false;
    }
    if let Some(g) = obj.get("gcloud")
        && g != &serde_json::json!({"mode":"file"})
    {
        return false;
    }
    aws(&v["aws"]) && (!complete || profiles(&v["profiles"]).is_some())
}

fn hex(v: &Value, len: usize) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == len
            && s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    })
}

pub(crate) fn read(
    project: &Project,
    home: &Path,
    branch: Option<&str>,
) -> Option<(Record, Value)> {
    let identity = |p: &Path| {
        let m = p.symlink_metadata().ok()?;
        if !m.is_dir() || p.canonicalize().ok()? != p {
            return None;
        }
        Some(json!({"dev":m.dev(),"ino":m.ino()}))
    };
    let scope = json!({"projectRoot":project.root,"projectDir":project.dir,"nativeHome":home,"branch":branch,
        "rootIdentity":identity(&project.root)?,"dirIdentity":identity(&project.dir)?,"homeIdentity":identity(home)?});
    let base = project.dir.join(".internal/native-runs");
    let key = super::instance_key(branch)?;
    let dir = Directory::hold(&base, false)?;
    let ignore = Record::registry(&base.join(".gitignore"), 2)?;
    if ignore.contents() != b"*\n" {
        return None;
    }
    let file = Record::read(&base.join(format!("{key}.json")), 1024 * 1024)?;
    let doc: Value = serde_json::from_slice(file.contents()).ok()?;
    let mapping = &doc["run"];
    if doc["version"] != 1
        || doc["scope"] != scope
        || !selectors(mapping)
        || !hex(&mapping["run"], 32)
        || !hex(&mapping["namespace"], 64)
        || !hex(&mapping["owner"], 32)
        || !hex(&mapping["planId"], 64)
    {
        return None;
    }
    dir.check()?;
    Some((file, mapping.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn a_detached_or_partial_mapping_cannot_pass_as_a_legacy_run() {
        let mut value = json!({"namespace":"n","owner":"o","planId":"p","run":"r"});
        assert!(selectors(&value));
        value["detached"] = json!(true);
        assert!(!selectors(&value));
        value["profiles"] = json!(["tools", "web"]);
        assert!(!selectors(&value));
        value["aws"] = json!(null);
        value["effectiveEnvName"] = json!(null);
        assert!(selectors(&value));
        value["profiles"] = json!(["web", "tools"]);
        assert!(!selectors(&value));
        value["profiles"] = json!([]);
        value["unmanagedEnvironment"] = json!(true);
        assert!(!selectors(&value));
        value["effectiveEnvName"] = json!("branch-a");
        assert!(selectors(&value));
        value["baseOnlyEnvironment"] = json!(true);
        assert!(!selectors(&value));
    }
}
