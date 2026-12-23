//! Translate filenames and access policy without opening any mounted file.
use super::*;
use workload::{inside, literal};

fn path(raw: &Value) -> Option<String> {
    let val = literal(raw.as_str()?)?;
    (!val.is_empty() && !val.contains(['\\', '\r', '\n', ':'])).then_some(val)
}

fn file(input: &Value) -> Option<Value> {
    if !only(input, &["file"]) {
        return None;
    }
    let decoded = path(&input["file"])?;
    if decoded.starts_with(['/', '~']) || decoded.ends_with('/') {
        return None;
    }
    let path = inside(&format!(".hack/{decoded}"))?;
    (!matches!(path.as_str(), "." | ".hack")).then(|| json!({"file":path}))
}

fn definitions(kind: &str, input: &Value, out: &mut Value, fields: &mut Fields) {
    let path = pointer("", kind);
    let Some(declarations) = input.as_object() else {
        fields.refuse(COMPOSE, &path, "invalid_file_declarations");
        return;
    };
    fields.exact(COMPOSE, &path, &path);
    let mut files = json!({});
    for (id, raw) in declarations {
        let p = pointer(&path, id);
        if let Some(value) = file(raw).filter(|_| id.len() <= 63 && name(id)) {
            files[id] = value;
            fields.exact(COMPOSE, &p, &p);
            let key = pointer(&p, "file");
            fields.mark(COMPOSE, &key, &key, "compose_file_source_rebased", false);
        } else {
            fields.refuse(COMPOSE, &p, "invalid_or_unsupported_file_declaration");
        }
    }
    out[kind] = files;
}
fn absolute(target: &str) -> bool {
    target
        .strip_prefix('/')
        .is_some_and(|rest| rest.split('/').all(|p| !matches!(p, "" | "." | "..")))
}
pub(super) fn mount_target(target: &str) -> bool {
    absolute(target)
        && target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b))
}
fn grant(kind: &str, raw: &Value) -> Option<Value> {
    let id = if let Some(s) = raw.as_str() {
        s
    } else if only(raw, &["source", "target", "mode"]) {
        raw["source"].as_str()?
    } else {
        return None;
    };
    if !name(id) || id.len() > 63 {
        return None;
    }
    if let Some(mode) = raw.get("mode")
        && mode != "0444"
        && mode.as_f64() != Some(0o444 as f64)
    {
        return None;
    }
    let target = if let Some(v) = raw.get("target") {
        let target = path(v)?;
        if absolute(&target) {
            target
        } else if kind == "secret"
            && !target.contains('/')
            && !target.starts_with('~')
            && !matches!(target.as_str(), "." | "..")
        {
            format!("/run/secrets/{target}")
        } else {
            return None;
        }
    } else if kind == "secret" {
        format!("/run/secrets/{id}")
    } else {
        format!("/{id}")
    };
    Some(json!({(kind):id,"target":target,"access":"read-only","mode":"0444"}))
}
fn grants(
    kind: &str,
    raw: &Value,
    src: &str,
    dest: &str,
    mounts: &mut Vec<Value>,
    fields: &mut Fields,
) {
    let Some(list) = raw.as_array() else {
        fields.refuse(COMPOSE, src, "invalid_file_grants");
        return;
    };
    fields.mark(COMPOSE, src, dest, "compose_explicit_file_grants", false);
    for (i, v) in list.iter().enumerate() {
        let from = format!("{src}/{i}");
        let Some(entry) = grant(kind, v) else {
            fields.refuse(COMPOSE, &from, "invalid_or_unsupported_file_grant");
            continue;
        };
        let to = format!("{dest}/{}", mounts.len());
        fields.mark(
            COMPOSE,
            &from,
            &to,
            "compose_linux_file_grant_policy",
            false,
        );
        fields.exact(COMPOSE, &pointer(&from, "source"), &pointer(&to, kind));
        for (key, normalized) in [
            ("target", "compose_file_target_normalized"),
            ("mode", "compose_file_mode_octal"),
        ] {
            fields.mark(
                COMPOSE,
                &pointer(&from, key),
                &pointer(&to, key),
                if v[key] == entry[key] {
                    "exact"
                } else {
                    normalized
                },
                false,
            );
        }
        mounts.push(entry);
    }
}
pub(super) fn files(doc: &Value, out: &mut Value, fields: &mut Fields) {
    for key in ["configs", "secrets"] {
        if let Some(v) = doc.get(key) {
            definitions(key, v, out, fields);
        }
    }
    let Some(services) = doc["services"].as_object() else {
        return;
    };
    for (key, source) in services {
        let p = pointer("/services", key);
        let dest = pointer(&mapping::target(out, &p), "mounts");
        let Some(service) = mapping::owner(out, key) else {
            continue;
        };
        let mut mounts = service["mounts"].as_array().cloned().unwrap_or_default();
        for (kind, key) in [("config", "configs"), ("secret", "secrets")] {
            if let Some(raw) = source.get(key) {
                grants(kind, raw, &pointer(&p, key), &dest, &mut mounts, fields);
            }
        }
        if !mounts.is_empty() {
            service["mounts"] = Value::Array(mounts);
        }
    }
}

fn bind(v: &Value) -> Option<Value> {
    if !(only(v, &["type", "source", "target", "read_only", "bind"])
        && v["type"] == "bind"
        && v["bind"] == json!({"create_host_path":false}))
    {
        return None;
    }
    let origin = path(&v["source"])?;
    let target = path(&v["target"])?;
    let read_only = v
        .get("read_only")
        .unwrap_or(&Value::Bool(false))
        .as_bool()?;
    if origin.encode_utf16().count() > 1024
        || !matches!(origin.split('/').next(), Some("." | ".."))
        || !mount_target(&target)
    {
        return None;
    }
    let source = inside(&format!(".hack/{origin}"))?;
    if source.split('/').count() > 32
        || [".git", ".hack/.internal", ".hack/.branch"]
            .iter()
            .any(|p| {
                source == *p
                    || source
                        .strip_prefix(p)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
    {
        return None;
    }
    Some(
        json!({"source":source,"target":target,"access":if read_only{"read-only"}else{"read-write"}}),
    )
}

fn project_mounts(raw: &Value) -> Option<Vec<Value>> {
    let mounts = raw
        .as_array()?
        .iter()
        .map(bind)
        .collect::<Option<Vec<_>>>()?;
    if mounts.is_empty() {
        return None;
    }
    // A slash makes siblings with a common prefix distinct. Sorting lets
    // us check containment without rescanning every ancestor of a long path.
    let mut keys = mounts
        .iter()
        .map(|v| format!("{}/", v["target"].as_str().unwrap()))
        .collect::<Vec<_>>();
    keys.sort_unstable();
    if keys.windows(2).any(|w| w[1].starts_with(&w[0])) {
        return None;
    }
    Some(mounts)
}
pub(super) fn binds(doc: &Value, out: &mut Value, fields: &mut Fields) {
    let Some(services) = doc["services"].as_object() else {
        return;
    };
    for (key, source) in services {
        let p = pointer("/services", key);
        let dest = pointer(&mapping::target(out, &p), "mounts");
        let Some(service) = mapping::owner(out, key) else {
            continue;
        };
        if service.get("mounts").is_some() {
            continue;
        }
        let Some(mounts) = project_mounts(&source["volumes"]) else {
            continue;
        };
        let src = pointer(&p, "volumes");
        fields.mark(COMPOSE, &src, &dest, "compose_bind_source_rebased", true);
        for i in 0..mounts.len() {
            let from = format!("{src}/{i}");
            let to = format!("{dest}/{i}");
            fields.mark(
                COMPOSE,
                &pointer(&from, "source"),
                &pointer(&to, "source"),
                "compose_bind_source_rebased",
                false,
            );
            fields.exact(COMPOSE, &pointer(&from, "target"), &pointer(&to, "target"));
            fields.exact(
                COMPOSE,
                &pointer(&from, "read_only"),
                &pointer(&to, "access"),
            );
            fields.mark(
                COMPOSE,
                &pointer(&from, "bind"),
                &to,
                "no_host_path_creation",
                true,
            );
            fields.mark(COMPOSE, &pointer(&from, "type"), &to, "source_bind", false);
        }
        service["mounts"] = Value::Array(mounts);
    }
}
