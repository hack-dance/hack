//! The Compose editor exposes a narrow view of the original YAML. A field
//! that cannot be changed without affecting another node stays source-only.
use super::*;

fn number(raw: &str) -> Option<u16> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u16>().ok().filter(|n| *n > 0)
}
fn ports(s: &Yaml) -> Option<Vec<Value>> {
    let mut out = Vec::new();
    if let Some(raw) = s.get("ports").filter(|v| !v.is_null()) {
        for p in raw.as_sequence().into_iter().flatten() {
            if let Some(map) = p.as_mapping() {
                let mut item = json!({});
                for (k, v) in map {
                    let key = k.as_str()?;
                    if matches!(
                        key,
                        "target"
                            | "published"
                            | "host_ip"
                            | "protocol"
                            | "mode"
                            | "name"
                            | "app_protocol"
                    ) && (v.is_number() || v.as_str().is_some_and(|s| !privacy::private(s)))
                    {
                        item[key] = serde_json::to_value(v).ok()?;
                    }
                }
                out.push(item);
            } else if p.is_number() || p.as_str().is_some_and(|v| !privacy::private(v)) {
                out.push(serde_json::to_value(p).ok()?);
            }
        }
    }
    Some(out)
}
pub(super) fn labels(s: &Yaml) -> Option<IndexMap<&str, &str>> {
    let mut labels = IndexMap::new();
    if let Some(raw) = s.get("labels") {
        if let Some(map) = raw.as_mapping() {
            for (key, value) in map {
                labels.insert(key.as_str()?, value.as_str().unwrap_or(""));
            }
        } else {
            for cell in raw.as_sequence()? {
                let entry = cell.as_str()?;
                let (k, v) = entry.split_once('=').unwrap_or((entry, ""));
                labels.insert(k, v);
            }
        }
    }
    Some(labels)
}
pub(super) fn site(text: &str, upstream: Option<u16>) -> Option<Value> {
    let (scheme, host) = text.split_once("://").unwrap_or(("https", text));
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let (host, port) = match host.split_once(':') {
        Some((h, p)) => (h, Some(number(p)?)),
        None => (host, None),
    };
    if host.len() > 253
        || !host.split('.').all(|s| {
            !s.is_empty()
                && s.len() <= 63
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return None;
    }
    Some(json!({"host":host,"tls":scheme!="http","port":upstream.or(port),"from":["2"]}))
}
fn routes(
    s: &Yaml,
    qualify: Option<&impl Fn(&str) -> Option<String>>,
    missing: bool,
    dropped: &mut bool,
) -> Option<(Vec<Value>, Value)> {
    let labels = labels(s)?;
    let mut routes = vec![];
    let count = labels
        .keys()
        .filter(|k| **k == "caddy" || k.starts_with("caddy.") || k.starts_with("caddy_"))
        .count();
    let mut edit = if count == 0 {
        json!({"sites":"","port":null})
    } else {
        Value::Null
    };
    for (&key, &sites) in &labels {
        if key != "caddy"
            && !key
                .strip_prefix("caddy_")
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let port = labels
            .get(format!("{key}.reverse_proxy").as_str())
            .and_then(|s| number(s.strip_prefix("{{upstreams ")?.strip_suffix("}}")?));

        let mut valid = true;
        let mut seen = BTreeSet::new();
        let mut public = vec![];
        let mut removed = false;
        for name in sites
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
        {
            if privacy::private(name) {
                removed = true;
                continue;
            }
            public.push(name);
            let Some(mut row) = site(name, port) else {
                valid = false;
                continue;
            };
            if let Some(qualify) = qualify {
                let Some(host) = qualify(row["host"].as_str()?) else {
                    continue;
                };
                if privacy::private(&host) {
                    continue;
                }
                row["host"] = json!(host);
                row["from"] = json!(["2", "6"]);
                if !seen.insert(serde_json::to_string(&row).ok()?) {
                    continue;
                }
            }
            if !missing {
                routes.push(row);
            }
        }
        if !public.is_empty() && qualify.is_some() && seen.is_empty() {
            *dropped = true;
        }
        if valid && !public.is_empty() && count == 2 && key == "caddy" && port.is_some() {
            let visible = if removed {
                public.join(", ")
            } else {
                sites.to_owned()
            };
            edit = json!({"sites":visible,"port":port});
        }
    }
    if s.get("extends").is_some() {
        edit = Value::Null;
    }
    Some((routes, edit))
}

fn dependencies(s: &Yaml, complete: bool) -> (Vec<String>, bool) {
    let mut names = vec![];
    let mut valid = true;
    if let Some(d) = s.get("depends_on") {
        if let Some(map) = d.as_mapping() {
            for (name, opts) in map {
                let Some(name) = name.as_str() else {
                    valid = false;
                    continue;
                };
                names.push(name.to_owned());
                valid &= opts.is_mapping()
                    && (opts
                        .get("condition")
                        .and_then(Yaml::as_str)
                        .is_some_and(port::condition)
                        || !complete && opts.get("condition").is_none());
            }
        } else if let Some(list) = d.as_sequence() {
            for name in list {
                if let Some(name) = name.as_str() {
                    names.push(name.to_owned());
                } else {
                    valid = false;
                }
            }
        } else {
            valid = false;
        }
    }
    valid &= names.iter().all(|n| {
        !n.is_empty()
            && n.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    });
    (names, valid)
}

fn issue(nodes: Option<&layout::Node>, name: &str, field: &str, message: &str) -> Value {
    let line = nodes
        .and_then(|n| n.get(name))
        .and_then(|n| n.get(field))
        .map(|n| n.line);
    let public = if privacy::private(name) {
        "[redacted]"
    } else {
        name
    };
    json!({"layer":"2","path":["services",public,field],"line":line,"code":"E_CONFIG_INVALID","message":message})
}
fn valid_includes(list: &Yaml) -> bool {
    let path = |v: &Yaml| v.as_str().is_some_and(|s| !s.trim().is_empty());
    list.as_sequence().is_some_and(|list| {
        list.iter().all(|entry| {
            if path(entry) {
                return true;
            }
            entry.get("path").is_some_and(|p| {
                path(p)
                    || p.as_sequence()
                        .is_some_and(|l| !l.is_empty() && l.iter().all(path))
            }) && entry
                .get("project_directory")
                .is_none_or(|v| v.is_null() || v.is_string())
                && entry.get("env_file").is_none_or(|v| {
                    v.is_null() || path(v) || v.as_sequence().is_some_and(|l| l.iter().all(path))
                })
        })
    })
}
pub(super) fn invalid_line(text: &str) -> Option<usize> {
    let doc: Yaml = match serde_yaml_ng::from_str(text) {
        Ok(doc) => doc,
        Err(error) => return Some(error.location().map_or(1, |m| m.line())),
    };
    let includes = doc.get("include").filter(|i| !i.is_null());
    if includes.is_some_and(|i| !valid_includes(i)) {
        return Some(1);
    }
    let valid = doc.get("services").is_some_and(Yaml::is_mapping)
        || (doc.get("services").is_none()
            && includes
                .and_then(Yaml::as_sequence)
                .is_some_and(|v| !v.is_empty()));
    (!valid).then_some(1)
}

fn parse_error(line: usize) -> Value {
    json!({"layer":"2","path":[],"line":line,"code":"E_CONFIG_PARSE","message":"Expected Compose YAML with a services map or an include list."})
}

pub(super) fn rows(
    text: &str,
    qualify: Option<&impl Fn(&str) -> Option<String>>,
    missing: bool,
    issues: &mut Vec<Value>,
) -> Option<Vec<Value>> {
    let yaml: Yaml = match serde_yaml_ng::from_str(text) {
        Ok(doc) => doc,
        Err(err) => {
            issues.push(parse_error(err.location().map_or(1, |m| m.line())));
            return Some(vec![]);
        }
    };
    let layout = layout::Node::parse(text);
    let nodes = layout.as_ref().and_then(|n| n.get("services"));
    let includes = yaml.get("include").filter(|i| !i.is_null());
    let Some(all) = yaml.get("services").and_then(Yaml::as_mapping) else {
        if yaml.get("services").is_some()
            || !includes
                .and_then(Yaml::as_sequence)
                .is_some_and(|l| !l.is_empty())
        {
            issues.push(parse_error(1));
        }
        return Some(vec![]);
    };
    if includes.is_some_and(|v| !valid_includes(v)) {
        issues.push(parse_error(1));
    }
    let complete = includes.is_none() && !all.values().any(|s| s.get("extends").is_some());
    let mut out = vec![];
    let mut graph = IndexMap::new();
    for (key, s) in all {
        let name = key.as_str()?;
        let node = nodes.and_then(|n| n.get(name));
        let hidden = privacy::private(name);
        if !s.is_mapping() {
            let public = if hidden { "[redacted]" } else { name };
            issues.push(json!({"layer":"2","path":["services",public],"line":node.map(|n|n.line),"code":"E_CONFIG_PARSE","message":"A Compose service must be an object."}));
            continue;
        }
        let visible_ports = ports(s)?;
        if s.get("ports")
            .filter(|v| !v.is_null())
            .is_some_and(|v| !v.as_sequence().is_some_and(|l| l.iter().all(port::source)))
        {
            issues.push(issue(
                nodes,
                name,
                "ports",
                "Use valid port mappings with a target port between 1 and 65535.",
            ));
        }
        let (mut deps, valid) = dependencies(s, complete);
        let problem = if !valid {
            Some("Use a list of services or give each mapped dependency a valid condition.".into())
        } else if deps.iter().any(|n| n == name) {
            Some("A service cannot depend on itself.".into())
        } else if complete {
            deps.iter()
                .find(|&n| {
                    !all.contains_key(n.as_str())
                        && s["depends_on"]
                            .get(n.as_str())
                            .and_then(|v| v.get("required"))
                            .and_then(Yaml::as_bool)
                            != Some(false)
                })
                .map(|n| {
                    if privacy::private(n) {
                        "depends_on names a service that is not defined.".into()
                    } else {
                        format!("depends_on names a service that is not defined: {n}")
                    }
                })
        } else {
            None
        };
        if let Some(message) = problem {
            issues.push(issue(nodes, name, "depends_on", &message));
        }
        if complete {
            let existing = deps
                .iter()
                .filter(|n| n.as_str() != name && all.get(n.as_str()).is_some_and(Yaml::is_mapping))
                .cloned()
                .collect::<Vec<_>>();
            graph.insert(name, existing);
        }
        if hidden {
            continue;
        }
        deps.retain(|d| !privacy::private(d));
        let shared = s.get("<<").is_some()
            || node.is_some_and(|n| n.shared)
            || nodes.is_some_and(|n| n.shared);
        let image = s
            .get("image")
            .and_then(Yaml::as_str)
            .filter(|s| !privacy::private(s));
        let mut dropped = false;
        let (routes, mut edit) = routes(s, qualify, missing, &mut dropped)?;
        if shared
            || node.and_then(|n| n.get("labels")).is_some_and(|n| {
                n.shared
                    || n.get("caddy").is_some_and(|v| v.shared)
                    || n.get("caddy.reverse_proxy").is_some_and(|v| v.shared)
                    || s["labels"].as_sequence().is_some_and(|list| {
                        let mut seen = BTreeSet::new();
                        list.iter().enumerate().any(|(i, label)| {
                            let key = label.as_str().unwrap_or("").split('=').next().unwrap_or("");
                            matches!(key, "caddy" | "caddy.reverse_proxy")
                                && (!seen.insert(key)
                                    || n.get(&i.to_string()).is_some_and(|item| item.shared))
                        })
                    })
            })
        {
            edit = Value::Null;
        }
        if dropped {
            issues.push(json!({"layer":"2","path":["services",name,"route"],"line":null,"code":"E_CONFIG_INVALID","message":"A Caddy label has no host in this project's route namespaces."}));
        }
        let fields = ["image", "ports", "depends_on"]
            .into_iter()
            .filter(|&field| {
                shared
                    || node
                        .and_then(|n| n.get(field))
                        .is_some_and(layout::Node::protected)
                    || s.get("extends").is_some()
                    || s.get(field).is_some_and(|v| {
                        v.is_mapping()
                            || v.as_sequence().is_some_and(|l| {
                                l.iter().any(|e| e.is_sequence() || e.is_mapping())
                            })
                    })
            })
            .collect::<Vec<_>>();
        out.push(
            json!({"name":name,"image":image,"ports":visible_ports,"depends_on":deps,
            "routes":routes,"route_edit":edit,"source_fields":fields}),
        );
    }
    let mut done = BTreeSet::new();
    while !graph.is_empty() {
        let before = graph.len();
        graph.retain(|&name, deps| {
            if deps.iter().all(|d| done.contains(d.as_str())) {
                done.insert(name);
                false
            } else {
                true
            }
        });
        if before == graph.len() {
            issues.push(issue(
                nodes,
                graph.first()?.0,
                "depends_on",
                "The service graph has a dependency cycle.",
            ));
            break;
        }
    }
    Some(out)
}
