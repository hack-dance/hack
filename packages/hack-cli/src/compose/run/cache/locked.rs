//! Version 1 initializer protocol. The image runs the exact declared argv
//! under a lock on the shared volume. The shell template is also compiled
//! into the compatibility executable.
use super::{Declaration, Generated, Value, json};
use hack_runtime_core::Hex;
use sha2::{Digest, Sha256};
use std::path::Path;

pub(super) const PROTOCOL: &str = "hack.dependencies.cache-protocol";
const GENERATION: &str = "hack.dependencies.cache-generation";
const VERIFY: &str = "hack.dependencies.cache-verify";
const MOUNT: &str = "/hack-dependency-cache-install.sh";
const TEMPLATE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../src/lib/dependency-cache.sh.in"
));

fn safe(path: &str) -> bool {
    path.len() <= 1024
        && path.strip_prefix('/').is_some_and(|tail| {
            tail.split('/').all(|s| {
                !matches!(s, "" | "." | "..")
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            })
        })
}
fn overlaps(a: &str, b: &str) -> bool {
    Path::new(a).starts_with(b) || Path::new(b).starts_with(a)
}

fn target<'a>(spec: &'a Value, volume: &str) -> Option<&'a str> {
    if spec.get("env_file").is_some()
        || spec.get("environment").is_some_and(|v| {
            !v.as_array().is_some_and(Vec::is_empty) && !v.as_object().is_some_and(|m| m.is_empty())
        })
    {
        return None;
    }
    let mut selected = None;
    let mut mounts = Vec::new();
    for entry in spec.get("volumes")?.as_array()? {
        let (name, chosen) = if let Some(raw) = entry.as_str() {
            let mut fields = raw.split(':');
            let chosen = fields.next()? == volume;
            let name = fields.next()?;
            if chosen && (fields.next().is_some_and(|mode| mode != "rw") || fields.next().is_some())
            {
                return None;
            }
            (name, chosen)
        } else {
            let chosen = entry["source"] == volume;
            if chosen
                && (entry["type"] != "volume"
                    || entry.get("read_only").is_some_and(|v| v != false)
                    || entry["volume"].get("subpath").is_some())
            {
                return None;
            }
            (entry.get("target")?.as_str()?, chosen)
        };
        if !safe(name) || overlaps(name, MOUNT) {
            return None;
        }
        if chosen && selected.replace(name).is_some() {
            return None;
        }
        mounts.push(name);
    }
    let path = selected?;
    if overlaps(path, "/etc/hack/ca")
        || mounts
            .iter()
            .filter(|p| Path::new(p).starts_with(path))
            .count()
            != 1
    {
        return None;
    }
    Some(path)
}
fn consumers(sel: &super::Selection, item: &Declaration) -> Option<()> {
    let volume = item.volume;
    let definition = sel.yaml.get("volumes")?.as_mapping()?.get(volume)?;
    if sel.yaml.get("include").is_some()
        || definition
            .get("external")
            .is_some_and(|v| v.as_bool() != Some(false))
        || definition.get("name").is_some()
    {
        return None;
    }
    for (name, service) in sel.yaml.get("services")?.as_mapping()? {
        if service.get("extends").is_some() || service.get("volumes_from").is_some() {
            return None;
        }
        if name.as_str()? == item.service {
            continue;
        }
        let Some(mounts) = service.get("volumes") else {
            continue;
        };
        for mount in mounts.as_sequence()? {
            let readonly = if let Some(short) = mount.as_str() {
                let mut parts = short.split(':');
                if parts.next() != Some(volume) {
                    continue;
                }
                parts.next()?;
                parts.next() == Some("ro") && parts.next().is_none()
            } else {
                if mount.get("source").and_then(|s| s.as_str()) != Some(volume) {
                    continue;
                }
                mount.get("type")?.as_str()? == "volume" && mount.get("read_only")?.as_bool()?
            };
            let gate = service.get("depends_on")?.get(item.service)?;
            if !readonly
                || gate.get("condition")?.as_str()? != "service_completed_successfully"
                || gate
                    .get("required")
                    .is_some_and(|v| v.as_bool() != Some(true))
            {
                return None;
            }
        }
    }
    Some(())
}

pub(super) fn validate(sel: &super::Selection, items: &[Declaration]) -> Option<()> {
    for item in items.iter().filter(|item| item.locked()) {
        if items.iter().filter(|d| d.volume == item.volume).count() != 1 {
            return None;
        }
        // Protocol label arrays cannot be ambiguous. Retain the exact bytes
        // used to hash the initializer's verification command.
        if let Some(labels) = item.spec["labels"].as_array() {
            if labels.len() != item.labels.len() {
                return None;
            }
            for label in labels {
                let (name, value) = label.as_str()?.split_once('=')?;
                if name.is_empty() || item.labels.get(name).copied() != Some(value) {
                    return None;
                }
            }
        }
        consumers(sel, item)?;
    }
    Some(())
}

fn argv(v: &Value) -> Option<Vec<&str>> {
    let list = v.as_array()?;
    if list.is_empty() || list.len() > 128 || list[0].as_str()?.is_empty() {
        return None;
    }
    list.iter()
        .map(|v| {
            v.as_str()
                .filter(|s| !s.contains('\0') && s.encode_utf16().count() <= 8192)
        })
        .collect()
}
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r#"'\''"#))
}

fn script(command: &[&str], verify: &[&str], path: &str, key: &str) -> Option<String> {
    let checks = command
        .iter()
        .enumerate()
        .map(|(i, s)| format!(r#"[ "${{{}}}" = {} ] || reject_command"#, i + 1, quote(s)))
        .collect::<Vec<_>>()
        .join("\n  ");
    let verify = verify
        .iter()
        .map(|s| quote(s))
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::new();
    let mut template = TEMPLATE;
    for (marker, value) in [
        ("@@COUNT@@", command.len().to_string()),
        ("@@CHECKS@@", checks),
        ("@@TARGET@@", quote(path)),
        ("@@FINGERPRINT@@", quote(key)),
        ("@@VERIFY@@", verify),
    ] {
        let (before, after) = template.split_once(marker)?;
        out.push_str(before);
        out.push_str(&value);
        template = after;
    }
    out.push_str(template);
    Some(out)
}

impl Declaration<'_> {
    pub(super) fn locked(&self) -> bool {
        self.labels.contains_key(PROTOCOL)
    }

    pub(super) fn protocol_identity(&self, identity: &mut Value) -> Option<()> {
        if !self.locked() {
            return Some(());
        }
        let spec = &self.spec;
        if self.labels.get(PROTOCOL).copied() != Some("locked-v1")
            || !spec["entrypoint"].as_array()?.is_empty()
        {
            return None;
        }
        let verify = self.labels.get(VERIFY)?;
        let generation = spec["labels"]
            .get(GENERATION)
            .cloned()
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| json!(self.labels.get(GENERATION).copied().unwrap_or("0")));
        identity.as_object_mut()?.extend(json!({"protocol":"locked-v1","generation":generation,
            "verify":verify,"command":spec["command"],"entrypoint":spec["entrypoint"],"environment":spec["environment"],
            "workingDir":spec["working_dir"]}).as_object()?.clone());
        Some(())
    }

    pub(super) fn installer_script(
        &self,
        dir: &Path,
        key: &str,
        doc: &mut Value,
    ) -> Option<Generated> {
        let target = target(&self.spec, self.volume)?;
        let verify: Value = serde_json::from_str(self.labels.get(VERIFY)?).ok()?;
        let text = script(&argv(&self.spec["command"])?, &argv(&verify)?, target, key)?;
        let digest = format!("{:x}", Hex(Sha256::digest(self.service.as_bytes())));
        let name = format!("dependency-cache-{key}-{}.sh", &digest[..12]);
        let file = Generated::installer(dir, &name, text)?;
        // Escape Compose interpolation in the host path. No user argument is
        // interpreted as source text by either Compose or the host shell.
        let source = file.path.to_str()?.replace('$', "$$");
        doc["services"][self.service] = json!({"entrypoint":["/bin/sh",MOUNT],
            "volumes":[{"type":"bind","source":source,"target":MOUNT,"read_only":true}]});
        Some(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn locked_target_must_be_writable_disjoint_and_unambiguous() {
        let mut spec = json!({"volumes":["data:/deps:rw","./src:/app"]});
        assert_eq!(target(&spec, "data"), Some("/deps"));
        for mount in [
            "src:/deps",
            "data:/second",
            "src:/deps/child",
            "src:../bad",
            "src:/hack-dependency-cache-install.sh",
        ] {
            spec["volumes"][1] = json!(mount);
            assert!(target(&spec, "data").is_none(), "{mount}");
        }
        for mount in [
            "data:/deps:ro",
            "data:/etc",
            "data:/a/../b",
            "data:/deps:rw:extra",
        ] {
            spec["volumes"] = json!([mount]);
            assert!(target(&spec, "data").is_none(), "{mount}");
        }
        spec["volumes"] = json!([{"type":"volume","source":"data","target":"/deps"}]);
        assert_eq!(target(&spec, "data"), Some("/deps"));
        spec["volumes"][0]["volume"] = json!({"subpath":"one"});
        assert!(target(&spec, "data").is_none());
        spec["volumes"] = json!(["data:/deps"]);
        spec["environment"] = json!({"VARIABLE":"value"});
        assert!(target(&spec, "data").is_none());
    }
    #[test]
    fn argument_boundaries_and_quotes_survive_template_expansion() {
        let rendered = script(
            &["true", "a'b @@TARGET@@", ""],
            &["which", "@@COUNT@@"],
            "/deps",
            "aaaaaaaaaaaaaaaa",
        )
        .unwrap();
        assert!(rendered.contains(r#"[ "${2}" = 'a'\''b @@TARGET@@' ]"#));
        assert!(rendered.contains(r#"[ "${3}" = '' ]"#));
        assert!(rendered.contains("HOME=/tmp 'which' '@@COUNT@@' || fail"));
        assert!(rendered.contains("cache='/deps'\n"));
    }
}
