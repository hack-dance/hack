//! Use the parsed value for decisions and the source location for writing.
//! Reparse every proposed edit and compare the whole document before save.
use super::*;
use layout::Node;
use zeroize::Zeroizing;

type Form = Option<Result<Zeroizing<String>, Value>>;

fn scalar(value: &Yaml, old: &str, flow: bool) -> Option<String> {
    let Some(raw) = value.as_str() else {
        return value.as_u64().map(|n| n.to_string());
    };
    if old.starts_with('\'') && !raw.contains(['\n', '\r']) {
        return Some(format!("'{}'", raw.replace('\'', "''")));
    }
    if old.starts_with('"')
        || raw.contains(['\r', '\n'])
        || raw.trim() != raw
        || flow && raw.contains([',', '[', ']', '{', '}'])
        || serde_yaml_ng::from_str::<Yaml>(raw).ok().as_ref() != Some(value)
    {
        return serde_json::to_string(raw).ok();
    }
    Some(raw.to_owned())
}
fn indent(text: &str, at: usize) -> Option<&str> {
    let start = text.get(..at)?.rfind('\n').map_or(0, |p| p + 1);
    let raw = text.get(start..at)?;
    raw.bytes().all(|b| b == b' ').then_some(raw)
}
fn end(text: &str, at: usize) -> Option<usize> {
    Some(
        at + text
            .get(at..)?
            .find(['\r', '\n'])
            .unwrap_or(text.len() - at),
    )
}
fn replace(text: &str, start: usize, stop: usize, token: &str) -> Option<String> {
    text.get(start..stop)?;
    let mut result = text.to_owned();
    result.replace_range(start..stop, token);
    Some(result)
}
fn insert(text: &str, node: &Node, field: &str, value: &str) -> Option<String> {
    if node.flow {
        let pos = node.end.checked_sub(1)?;
        if text.as_bytes().get(pos) != Some(&b'}') {
            return None;
        }
        let prefix = if node.children.is_empty() { " " } else { ", " };
        replace(text, pos, pos, &format!("{prefix}{field}: {value} "))
    } else {
        let pad = indent(text, node.children.first()?.1.key)?;
        let at = end(text, node.end)?;
        let gap = if value.starts_with('\n') { "" } else { " " };
        replace(text, at, at, &format!("\n{pad}{field}:{gap}{value}"))
    }
}
fn finish(next: String, doc: Yaml) -> Form {
    let actual = serde_yaml_ng::from_str::<Yaml>(&next).ok()?;
    (actual == doc).then(|| Ok(Zeroizing::new(next)))
}
fn sequence(
    text: &str,
    source: Option<&Node>,
    parent: &Node,
    field: &str,
    old: &[Yaml],
    values: &mut [Yaml],
) -> Option<String> {
    let flow = source.map_or(parent.flow, |n| n.flow);
    let mut matched = BTreeSet::new();
    // Each original scalar can be kept once. Match by input order so
    // duplicate ports retain their own comments even after a reorder.
    let mut by_value =
        std::collections::BTreeMap::<(bool, String), std::collections::VecDeque<usize>>::new();
    for (i, value) in old.iter().enumerate() {
        if let Some(n) = value.as_u64() {
            by_value
                .entry((true, n.to_string()))
                .or_default()
                .push_back(i);
        }
        if let Some(name) = value.as_str() {
            by_value
                .entry((false, name.to_owned()))
                .or_default()
                .push_back(i);
        }
    }
    let previous = values
        .iter_mut()
        .map(|value| {
            let raw = value
                .as_str()
                .map(str::to_owned)
                .or_else(|| value.as_u64().map(|n| n.to_string()))?;
            let first = |number| by_value.get(&(number, raw.clone()))?.front().copied();
            let found = match (value.is_number(), field, first(false), first(true)) {
                (true, _, _, Some(i)) => (true, i),
                (false, "ports", s, Some(i)) if s.is_none_or(|j| i < j) => (true, i),
                (false, _, Some(i), _) => (false, i),
                _ => return None,
            };
            by_value.get_mut(&(found.0, raw))?.pop_front()?;
            matched.insert(found.1);
            *value = old[found.1].clone();
            Some(found.1)
        })
        .collect::<Vec<_>>();
    let mut unused = (0..old.len()).filter(|i| !matched.contains(i));
    let mut elements = vec![];
    for (v, retained) in values.iter().zip(previous) {
        let current = retained
            .or_else(|| unused.next())
            .and_then(|i| source?.get(&i.to_string()));
        let raw = current.and_then(|n| text.get(n.start..n.end)).unwrap_or("");
        let mut token = if retained.is_some() {
            raw.to_owned()
        } else {
            scalar(v, raw, flow)?
        };
        if !flow && let Some(item) = current {
            let comment = text.get(item.end..end(text, item.end)?)?;
            if comment.trim_start().starts_with('#') {
                token.push_str(comment);
            }
        }
        elements.push(token);
    }
    let (start, stop, pad) = match source {
        Some(n) if n.flow => (n.start, n.end, ""),
        Some(n) => {
            let first = n.children.first()?.1;
            let start = text[..first.start].rfind('\n').map_or(0, |p| p + 1);
            let prefix = text.get(start..first.start)?;
            if prefix.trim() != "-" {
                return None;
            }
            let pad = &prefix[..prefix.find('-')?];
            (start + pad.len(), end(text, n.end)?, pad)
        }
        None if parent.flow => (0, 0, ""),
        None => (0, 0, indent(text, parent.children.first()?.1.key)?),
    };
    let body = if elements.is_empty() {
        "[]".to_owned()
    } else if flow {
        format!("[ {} ]", elements.join(", "))
    } else {
        let more = if source.is_none() { "  " } else { "" };
        let separator = format!("\n{pad}{more}- ");
        let first = if source.is_none() {
            separator.as_str()
        } else {
            "- "
        };
        if elements.len().saturating_mul(separator.len()) > 2 * 1024 * 1024 {
            return None;
        }
        format!("{first}{}", elements.join(&separator))
    };
    match source {
        Some(_) => replace(text, start, stop, &body),
        None => insert(text, parent, field, &body),
    }
}

pub(super) fn change(text: &str, name: &str, key: &str, value: &Value) -> Form {
    let path = ["services", name, key];
    let refuse = |message| Some(Err(patch::invalid("2", &path, None, message)));
    let Ok(mut doc) = serde_yaml_ng::from_str::<Yaml>(text) else {
        return refuse("Choose a service from this Compose file.");
    };
    let Some(service) = doc.get("services").and_then(|s| s.get(name)) else {
        return refuse("Choose a service from this Compose file.");
    };
    let root = Node::parse(text)?;
    let services = root.get("services")?;
    let node = services.get(name)?;
    let field = node.get(key);
    if services.shared
        || node.shared
        || !service.is_mapping()
        || service.get("<<").is_some()
        || service.get("extends").is_some()
        || field.is_some_and(Node::protected)
        || service.get(key).is_some_and(|v| {
            v.is_mapping()
                || v.as_sequence()
                    .is_some_and(|l| l.iter().any(|i| i.is_sequence() || i.is_mapping()))
        })
    {
        return refuse("Edit this service field in Source.");
    }
    let mut target = serde_yaml_ng::to_value(value).ok()?;
    let next = if key == "image" {
        if value
            .as_str()
            .is_none_or(|v| v.trim().is_empty() || privacy::private(v))
        {
            return refuse("Enter a container image reference.");
        }
        if let Some(old) = field {
            let token = scalar(&target, text.get(old.start..old.end)?, node.flow)?;
            replace(text, old.start, old.end, &token)?
        } else {
            insert(text, node, key, &scalar(&target, "", node.flow)?)?
        }
    } else {
        if key == "ports" {
            if !value
                .as_array()
                .is_some_and(|ports| ports.iter().all(port::short))
            {
                return refuse("Enter Compose port mappings.");
            }
        } else if !value.as_array().is_some_and(|list| {
            list.iter()
                .all(|v| v.as_str().is_some_and(|k| doc["services"].get(k).is_some()))
        }) {
            return refuse("Choose services defined in this Compose file.");
        }
        let old = service
            .get(key)
            .and_then(Yaml::as_sequence)
            .map(Vec::as_slice)
            .unwrap_or_default();
        sequence(text, field, node, key, old, target.as_sequence_mut()?)?
    };
    doc["services"][name][key] = target;
    finish(next, doc)
}

pub(super) fn route(text: &str, name: &str, sites: &str, port: &Value) -> Form {
    let path = ["services", name, "route"];
    let mut hosts = sites
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if hosts.is_empty() || !hosts.iter().all(|host| service::site(host, None).is_some()) {
        return Some(Err(patch::invalid(
            "2",
            &path,
            None,
            "Enter valid hostnames separated by commas.",
        )));
    }
    let Some(number) = port
        .as_u64()
        .or_else(|| port.as_str()?.trim().parse().ok())
        .filter(|n| (1..=65535).contains(n))
    else {
        return Some(Err(patch::invalid(
            "2",
            &["services", name, "route", "port"],
            None,
            "Use a port between 1 and 65535.",
        )));
    };
    let reject = || {
        Some(Err(patch::invalid(
            "2",
            &path,
            None,
            "Edit this route in Source.",
        )))
    };
    let rows = service::rows(
        text,
        None::<&fn(&str) -> Option<String>>,
        false,
        &mut vec![],
    )?;
    if !rows
        .iter()
        .any(|row| row["name"] == name && !row["route_edit"].is_null())
    {
        return reject();
    }
    let mut doc: Yaml = serde_yaml_ng::from_str(text).ok()?;
    let root = Node::parse(text)?;
    let svc = root.get("services")?.get(name)?;
    let old = &doc["services"][name];
    let labels = service::labels(old)?;
    if let Some(orig) = labels.get("caddy") {
        for private in orig
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| privacy::private(s))
        {
            if !hosts.contains(&private) {
                hosts.push(private);
            }
        }
    }
    let updates = [
        ("caddy", hosts.join(", ")),
        ("caddy.reverse_proxy", format!("{{{{upstreams {number}}}}}")),
    ];
    let mut next = text.to_owned();
    if let Some(node) = svc.get("labels") {
        let mut revised = old.get("labels")?.clone();
        let mut edits = vec![];
        for (key, value) in updates {
            if let Some(items) = revised.as_sequence_mut() {
                let mut changed = false;
                for (i, item) in items.iter_mut().enumerate() {
                    if !item
                        .as_str()?
                        .split_once('=')
                        .is_some_and(|(k, _)| k == key)
                    {
                        continue;
                    }
                    let target = Yaml::String(format!("{key}={value}"));
                    let position = node.get(&i.to_string())?;
                    edits.push((
                        position,
                        scalar(&target, text.get(position.start..position.end)?, node.flow)?,
                    ));
                    *item = target;
                    changed = true;
                    break;
                }
                if !changed {
                    if node.flow {
                        return None;
                    }
                    let first = node.children.first()?.1;
                    let line = text[..first.start].rfind('\n').map_or(0, |p| p + 1);
                    let prefix = text.get(line..first.start)?;
                    if prefix.trim() != "-" {
                        return None;
                    }
                    let target = Yaml::String(format!("{key}={value}"));
                    let at = end(&next, node.end)?;
                    let line = format!("\n{prefix}{}", scalar(&target, "", false)?);
                    next.insert_str(at, &line);
                    items.push(target);
                }
            } else if let Some(map) = revised.as_mapping_mut() {
                let target = Yaml::String(value);
                if let Some(position) = node.get(key) {
                    if position.shared {
                        return reject();
                    }
                    edits.push((
                        position,
                        scalar(&target, text.get(position.start..position.end)?, node.flow)?,
                    ));
                } else {
                    let layout = Node::parse(&next)?;
                    let parent = layout.get("services")?.get(name)?.get("labels")?;
                    next = insert(&next, parent, key, &scalar(&target, "", parent.flow)?)?;
                }
                map.insert(Yaml::String(key.to_owned()), target);
            } else {
                return reject();
            }
        }
        edits.sort_by_key(|(position, _)| std::cmp::Reverse(position.start));
        for (position, value) in edits {
            next = replace(&next, position.start, position.end, &value)?;
        }
        doc["services"][name]["labels"] = revised;
    } else {
        let mut values = serde_yaml_ng::Mapping::new();
        let mut rendered = vec![];
        for (key, value) in updates {
            let target = Yaml::String(value);
            rendered.push(format!("{key}: {}", scalar(&target, "", svc.flow)?));
            values.insert(Yaml::String(key.to_owned()), target);
        }
        let body = if svc.flow {
            format!("{{ {} }}", rendered.join(", "))
        } else {
            let pad = indent(text, svc.children.first()?.1.key)?;
            let sep = format!("\n{pad}  ");
            format!("{sep}{}", rendered.join(&sep))
        };
        next = insert(text, svc, "labels", &body)?;
        doc["services"][name]["labels"] = Yaml::Mapping(values);
    }
    finish(next, doc)
}
