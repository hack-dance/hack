//! A login launch may use engine-local volumes, anonymous container
//! paths and tmpfs. A host path requires an explicit manual start.
use serde_json::Value;

fn target(name: &str) -> bool {
    name.starts_with('/') && !name.contains(['$', ':'])
}

fn local(name: &str, def: &Value) -> bool {
    name.as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        && (def.is_null()
            || def.as_object().is_some_and(|value| {
                value
                    .keys()
                    .all(|k| matches!(k.as_str(), "driver" | "labels"))
                    && value.get("driver").is_none_or(|v| v == "local")
            }))
}
fn supported(mount: &Value, volumes: &Value) -> bool {
    let named = |key: &str| volumes.get(key).is_some();
    if let Some(spec) = mount.as_str() {
        let mut parts = spec.split(':');
        let Some(source) = parts.next() else {
            return false;
        };
        let Some(dest) = parts.next() else {
            return target(source);
        };
        return named(source)
            && target(dest)
            && parts.next().is_none_or(|m| {
                m.split(',')
                    .all(|s| matches!(s, "ro" | "rw" | "nocopy" | "volume-nocopy"))
            })
            && parts.next().is_none();
    }
    if mount.get("bind").is_some()
        || mount.get("image").is_some()
        || !mount["target"].as_str().is_some_and(target)
    {
        return false;
    }
    let source = mount.get("source");
    match mount["type"].as_str() {
        Some("tmpfs") => source.is_none(),
        Some("volume") => source.is_none_or(|v| v.as_str().is_some_and(named)),
        _ => false,
    }
}

pub(super) fn managed(doc: &Value) -> bool {
    let volumes = &doc["volumes"];
    if ["configs", "secrets"]
        .iter()
        .any(|key| !doc[key].is_null() && !doc[key].as_object().is_some_and(|o| o.is_empty()))
        || !(volumes.is_null()
            || volumes
                .as_object()
                .is_some_and(|v| v.iter().all(|(name, def)| local(name, def))))
    {
        return false;
    }
    doc["services"].as_object().is_some_and(|services| {
        !services.is_empty()
            && services.values().all(|service| {
                service.is_object()
                    && [
                        "configs",
                        "secrets",
                        "volumes_from",
                        "label_file",
                        "credential_spec",
                    ]
                    .iter()
                    .all(|k| service.get(k).is_none())
                    && service.get("volumes").is_none_or(|v| {
                        v.as_array()
                            .is_some_and(|mounts| mounts.iter().all(|m| supported(m, volumes)))
                    })
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn accept_only_mounts_contained_by_the_engine() {
        let mut doc = json!({"volumes":{"db":null},"services":{"db":{"volumes":["db:/data:rw,nocopy","/cache",{"type":"tmpfs","target":"/tmp"}]}}});
        assert!(managed(&doc));
        for bad in [
            json!("db:/data:rw,z"),
            json!("other:/data"),
            json!("db:/$HOME"),
            json!("./local:/tmp"),
            json!({"type":"volume","target":"/tmp","source":"/home"}),
            json!({"type":"tmpfs","target":"/tmp","bind":null}),
        ] {
            doc["services"]["db"]["volumes"][0] = bad;
            assert!(!managed(&doc));
        }
        doc["services"]["db"]["volumes"][0] =
            json!({"type":"volume","target":"/data","source":"db"});
        assert!(managed(&doc));
        doc["volumes"]["db"] = json!({"driver":"local","driver_opts":{"type":"none","o":"bind"}});
        assert!(!managed(&doc));
    }
}
