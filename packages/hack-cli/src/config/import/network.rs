//! Only import closed, explicitly attached Compose-owned bridges.
use super::*;
type Checked<T> = Result<T, (String, &'static str)>;
fn valid(key: &str) -> bool {
    key.len() <= 63 && name(key)
}
fn declaration(fields: &Fields, key: &str, v: &Value) -> Checked<Value> {
    if !valid(key) || matches!(key, "default" | "ingress") {
        return Err(("/networks".into(), "named_owned_bridge_required"));
    }
    let p = pointer("/networks", key);
    let map = v
        .as_object()
        .ok_or_else(|| (p.clone(), "owned_bridge_definition_required"))?;
    if let Some(k) = map
        .keys()
        .filter(|k| !matches!(k.as_str(), "driver" | "internal"))
        .min_by_key(|k| fields.position(&pointer(&p, k)))
    {
        return Err((pointer(&p, k), "unsupported_network_policy"));
    }
    if v.get("driver").is_some_and(|d| d != "bridge") {
        return Err((pointer(&p, "driver"), "owned_bridge_driver_required"));
    }
    let internal = v["internal"]
        .as_bool()
        .ok_or_else(|| (pointer(&p, "internal"), "explicit_internal_policy_required"))?;
    Ok(json!({"internal":internal}))
}

fn aliases<'a>(fields: &Fields, v: &'a Value, path: &str) -> Checked<BTreeSet<&'a str>> {
    let map = v
        .as_object()
        .ok_or_else(|| (path.to_owned(), "owned_bridge_attachment_required"))?;
    if let Some(k) = map
        .keys()
        .filter(|k| k.as_str() != "aliases")
        .min_by_key(|k| fields.position(&pointer(path, k)))
    {
        return Err((pointer(path, k), "unsupported_network_attachment"));
    }
    let mut keys = BTreeSet::new();
    if let Some(value) = v.get("aliases") {
        let items = value
            .as_array()
            .ok_or_else(|| (pointer(path, "aliases"), "static_network_aliases_required"))?;
        for (i, item) in items.iter().enumerate() {
            if !item.as_str().is_some_and(|s| valid(s) && keys.insert(s)) {
                return Err((
                    format!("{path}/aliases/{i}"),
                    "static_unique_network_alias_required",
                ));
            }
        }
    }
    Ok(keys)
}
fn attachments<'a>(
    src: &Value,
    seen: &BTreeMap<&'a str, BTreeSet<String>>,
    path: &str,
) -> Checked<Vec<&'a str>> {
    if seen.len() == 1 {
        let key = *seen.keys().next().unwrap();
        if src.as_object().is_some_and(|m| m.len() == 1)
            || src.as_array().is_some_and(|m| m.len() == 1 && m[0] == key)
        {
            return Ok(vec![key]);
        }
        return Err((path.into(), "single_owned_bridge_required"));
    }
    let Some(selected) = src.as_object() else {
        return Err((path.into(), "explicit_owned_bridge_attachments_required"));
    };
    if selected.is_empty() || selected.keys().any(|k| !seen.contains_key(k.as_str())) {
        return Err((path.into(), "closed_owned_bridge_attachments_required"));
    }
    Ok(seen
        .keys()
        .copied()
        .filter(|&k| selected.contains_key(k))
        .collect())
}
fn apply(doc: &Value, out: &mut Value, fields: &mut Fields) -> Checked<()> {
    let services = doc["services"]
        .as_object()
        .ok_or_else(|| ("/services".into(), "services_required"))?;
    let at = |key: &str| pointer(&pointer("/services", key), "networks");
    let Some(raw) = doc.get("networks") else {
        if let Some((key, _)) = services
            .iter()
            .filter(|(_, v)| v.get("networks").is_some())
            .min_by_key(|(k, _)| fields.position(&at(k)))
        {
            return Err((at(key), "owned_bridge_declaration_required"));
        }
        return Ok(());
    };
    let networks = raw
        .as_object()
        .filter(|m| matches!(m.len(), 1 | 2))
        .ok_or_else(|| ("/networks".into(), "single_owned_bridge_required"))?;
    let many = networks.len() == 2;
    let mut seen = BTreeMap::new();
    let mut used = BTreeSet::new();
    let mut definitions = json!({});
    for (key, network) in networks {
        definitions[key] = declaration(fields, key, network)?;
        seen.insert(key.as_str(), BTreeSet::new());
    }
    let mut plans = Vec::new();
    let mut ordered = services.iter().collect::<Vec<_>>();
    ordered.sort_by(|a, b| output::locale_cmp(a.0, b.0));
    for (id, input) in ordered {
        let path = at(id);
        let Some(v) = input.get("networks").filter(|_| valid(id)) else {
            return Err((
                path,
                if many {
                    "explicit_owned_bridge_attachments_required"
                } else {
                    "explicit_owned_bridge_attachment_required"
                },
            ));
        };
        let mut set = json!({});
        for key in attachments(v, &seen, &path)? {
            let aliases = if v.is_array() {
                BTreeSet::new()
            } else {
                aliases(fields, &v[key], &pointer(&path, key))?
            };
            let known = seen.get_mut(key).unwrap();
            if aliases
                .iter()
                .any(|&a| services.contains_key(a) || !known.insert(a.to_owned()))
            {
                return Err((format!("{path}/{key}/aliases"), "network_alias_collision"));
            }
            used.insert(key);
            set[key] = json!({"aliases":aliases});
        }
        plans.push((id, path, set));
    }
    if many && used.len() != networks.len() {
        return Err(("/networks".into(), "unused_owned_bridge"));
    }
    out["networks"] = definitions;
    fields.mark(
        COMPOSE,
        "/networks",
        "/networks",
        if many {
            "owned_bridges"
        } else {
            "owned_bridge"
        },
        true,
    );
    for (id, path, set) in plans {
        if let Some(service) = mapping::owner(out, id) {
            service["networks"] = set;
        }
        fields.mark(
            COMPOSE,
            &path,
            &mapping::target(out, &path),
            if many {
                "owned_bridge_attachments"
            } else {
                "owned_bridge_attachment"
            },
            true,
        );
    }
    Ok(())
}
pub(super) fn map(doc: &Value, out: &mut Value, fields: &mut Fields) -> bool {
    if let Err((path, why)) = apply(doc, out, fields) {
        fields.refuse(COMPOSE, &path, why);
        return false;
    }
    true
}
