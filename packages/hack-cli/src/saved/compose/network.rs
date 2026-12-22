//! A receipt authenticates the saved declaration. Docker ownership also needs
//! the exact physical bridge, policy and per-workload attachment set.
use super::generation::valid;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) type Attachments = BTreeMap<String, Vec<String>>;

pub(crate) fn physical(project: &str, key: &str) -> String {
    if key == "default" {
        format!("{project}_default")
    } else {
        format!("hack-net-{}-{project}-{}-{key}", project.len(), key.len())
    }
}

fn aliases(attachment: &Value) -> Option<Vec<String>> {
    let fields = attachment.as_object()?;
    if fields.is_empty() {
        return Some(vec![]);
    }
    if fields.len() != 1 {
        return None;
    }
    let mut list = fields
        .get("aliases")?
        .as_array()?
        .iter()
        .map(|alias| alias.as_str().filter(|s| valid(s)).map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    list.sort();
    Some(list)
}

fn attachments(project: &str, work: &Value) -> Option<Attachments> {
    let default = || BTreeMap::from([(physical(project, "default"), vec![])]);
    match work.get("networks") {
        None => Some(default()),
        Some(Value::Array(names)) if names.len() == 1 && names[0] == "default" => Some(default()),
        Some(Value::Object(map)) if !map.is_empty() => map
            .iter()
            .map(|(key, v)| {
                valid(key).then_some(())?;
                Some((physical(project, key), aliases(v)?))
            })
            .collect(),
        _ => None,
    }
}

fn owned(v: &Value, project: &str, owner: &str) -> bool {
    let labels = &v["labels"];
    labels["io.hack.native-config.version"] == "1"
        && labels["io.hack.native-config.instance"] == project
        && labels["io.hack.native-config.owner"] == owner
}

fn bridges(doc: &Value, project: &str, owner: &str) -> Option<BTreeMap<String, bool>> {
    let Some(definitions) = doc.get("networks") else {
        return Some(BTreeMap::from([(physical(project, "default"), false)]));
    };
    definitions
        .as_object()?
        .iter()
        .map(|(key, net)| {
            if !valid(key) || key == "ingress" || !owned(net, project, owner) {
                return None;
            }
            let name = physical(project, key);
            let fields = net.as_object()?;
            let named = net["name"] == name;
            let legacy = key == "default" && (fields.len() == 1 || (fields.len() == 2 && named));
            let internal = if legacy {
                false
            } else {
                if fields.len() != 4 || !named || net["driver"] != "bridge" {
                    return None;
                }
                net["internal"].as_bool()?
            };
            (key != "default" || !internal).then_some((name, internal))
        })
        .collect()
}

pub(super) struct Topology {
    pub networks: BTreeMap<String, bool>,
    pub workloads: BTreeMap<String, Attachments>,
}

pub(super) fn read(doc: &Value, project: &str, owner: &str, generation: &str) -> Option<Topology> {
    if doc["name"] != project {
        return None;
    }
    let networks = bridges(doc, project, owner)?;
    let rows = doc["services"].as_object()?;
    let mut used = BTreeSet::new();
    let mut claimed = BTreeSet::new();
    let mut workloads = BTreeMap::new();
    for (service, work) in rows {
        let labels = &work["labels"];
        if !valid(service)
            || !owned(work, project, owner)
            || labels["io.hack.native-config.generation"] != generation
            || !matches!(
                labels["io.hack.native-config.workload"].as_str(),
                Some("service" | "job")
            )
        {
            return None;
        }
        let selected = attachments(project, work)?;
        for (name, aliases) in &selected {
            let (name, _) = networks.get_key_value(name)?;
            used.insert(name);
            if aliases
                .iter()
                .any(|alias| rows.contains_key(alias) || !claimed.insert((name, alias.clone())))
            {
                return None;
            }
        }
        workloads.insert(service.clone(), selected);
    }
    (used.len() == networks.len()).then_some(Topology {
        networks,
        workloads,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn labels() -> Value {
        json!({"io.hack.native-config.version":"1","io.hack.native-config.instance":"demo","io.hack.native-config.owner":"owner"})
    }
    fn service() -> Value {
        let mut v = json!({"labels":labels()});
        v["labels"]["io.hack.native-config.workload"] = "service".into();
        v["labels"]["io.hack.native-config.generation"] = "selected".into();
        v
    }
    fn topology(doc: &Value) -> Option<Topology> {
        read(doc, "demo", "owner", "selected")
    }
    #[test]
    fn implicit_and_legacy_forms_still_select_only_the_default_bridge() {
        let mut doc = json!({"name":"demo","services":{"web":service()}});
        let expected = BTreeMap::from([("demo_default".into(), false)]);
        assert_eq!(topology(&doc).unwrap().networks, expected);
        doc["networks"] = json!({"default":{"labels":labels()}});
        doc["services"]["web"]["networks"] = json!(["default"]);
        assert_eq!(topology(&doc).unwrap().networks, expected);
        doc["networks"]["default"]["name"] = "another".into();
        assert!(topology(&doc).is_none());
        doc["networks"] = json!({});
        assert!(topology(&doc).is_none());
    }
    #[test]
    fn saved_policy_and_alias_claims_are_scoped_to_owned_bridges() {
        let mut doc = json!({"name":"demo","services":{"web":service(),"worker":service()},"networks":{
            "default":{"labels":labels()},
            "jobs":{"name":"hack-net-4-demo-4-jobs","driver":"bridge","internal":true,"labels":labels()}
        }});
        doc["services"]["worker"]["networks"] = json!({"jobs":{"aliases":["queue"]}});
        doc["services"]["web"]["networks"] = json!({"default":{"aliases":["queue"]}});
        let parsed = topology(&doc).unwrap();
        assert!(parsed.networks["hack-net-4-demo-4-jobs"]);
        assert_eq!(
            parsed.workloads["worker"]["hack-net-4-demo-4-jobs"],
            ["queue"]
        );
        for invalid in [
            json!({"jobs":{"aliases":["web"]}}),
            json!({"jobs":{"aliases":["dup","dup"]}}),
            json!({"jobs":{"ip":"0"}}),
            json!({"bad":{}}),
            json!({}),
            json!({"default":{}}),
            json!({"default":{"aliases":["queue"]},"jobs":{}}),
        ] {
            let mut changed = doc.clone();
            changed["services"]["worker"]["networks"] = invalid;
            assert!(topology(&changed).is_none());
        }
        for (field, value) in [
            ("name", json!("hack-net-4-demo-5-jobs")),
            ("driver", json!("host")),
            ("internal", json!("true")),
            ("labels", json!({})),
            ("external", json!(false)),
        ] {
            let mut changed = doc.clone();
            changed["networks"]["jobs"][field] = value;
            assert!(topology(&changed).is_none());
        }
    }
}
