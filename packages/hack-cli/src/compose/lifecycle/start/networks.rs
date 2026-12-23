//! A shared network matters only if this invocation would start a
//! service using it. Include required dependencies across profiles.
use super::*;
use indexmap::IndexSet;
use serde_yaml_ng::Value as Yaml;
use std::collections::HashSet;

fn names(value: Option<&Yaml>) -> Vec<&str> {
    match value {
        Some(Yaml::Mapping(m)) => m.keys().filter_map(Yaml::as_str).collect(),
        Some(Yaml::Sequence(s)) => s.iter().filter_map(Yaml::as_str).collect(),
        _ => vec![],
    }
}
fn selected<'a>(
    yaml: &'a Yaml,
    requested: &[&'a str],
    profiles: &IndexSet<String>,
) -> IndexSet<&'a str> {
    let mut networks = IndexSet::new();
    let (Some(shared), Some(services)) = (yaml.get("networks"), yaml.get("services")) else {
        return networks;
    };
    let active = |s: &str| {
        services
            .get(s)
            .and_then(|v| v.get("profiles"))
            .and_then(Yaml::as_sequence)
            .is_none_or(|p| {
                p.is_empty()
                    || p.iter()
                        .filter_map(Yaml::as_str)
                        .any(|name| profiles.contains(name))
            })
    };
    let mut queue = if requested.is_empty() {
        names(Some(services))
            .into_iter()
            .filter(|name| active(name))
            .collect()
    } else {
        requested.to_vec()
    };
    let mut seen = HashSet::new();
    while let Some(name) = queue.pop() {
        if !seen.insert(name) {
            continue;
        }
        let Some(def) = services.get(name) else {
            continue;
        };
        if let Some(deps) = def.get("depends_on") {
            for dep in names(Some(deps)) {
                let required = deps
                    .get(dep)
                    .and_then(|d| d.get("required"))
                    .and_then(Yaml::as_bool);
                if required != Some(false) || active(dep) {
                    queue.push(dep)
                }
            }
        }
        if def.get("network_mode").is_some() {
            continue;
        }
        let keys = match def.get("networks") {
            None if def.get("extends").is_none() => vec!["default"],
            list => names(list),
        };
        for key in keys {
            if let Some(entry) = shared.get(key)
                && entry.get("external").and_then(Yaml::as_bool) == Some(true)
            {
                let name = entry.get("name").and_then(Yaml::as_str).unwrap_or(key);
                if matches!(name, "hack-dev" | "hack-logging") {
                    networks.insert(name);
                }
            }
        }
    }
    networks
}
pub(super) fn shared<'a>(scope: &'a Scope) -> Result<IndexSet<&'a str>, Error> {
    let profiles = scope
        .selection
        .active_profiles(scope.cmd)
        .ok_or_else(conflict)?;
    Ok(selected(&scope.selection.yaml, scope.requested, &profiles))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_names_follow_profiles_optional_edges_and_network_mode() {
        let yaml: Yaml = serde_yaml_ng::from_str(
            r#"
services:
  web:
    network_mode: none
    depends_on:
      db: {condition: service_started}
      helper: {condition: service_started, required: false}
  db:
    profiles: [backend]
    networks: {ingress: {}, private: {}}
    depends_on: [web]
  helper:
    profiles: [tools]
  independent:
    networks: [private]
  quiet:
    network_mode: host
networks:
  default: {external: true, name: hack-logging}
  ingress: {external: true, name: hack-dev}
  private: {name: hack-logging}
"#,
        )
        .unwrap();
        let observed = |name: &[&str], active| {
            selected(&yaml, name, &active)
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        };
        assert_eq!(observed(&["web"], IndexSet::new()), ["hack-dev"]);
        assert_eq!(
            observed(&["web"], IndexSet::from(["tools".into()])),
            ["hack-logging", "hack-dev"]
        );
        assert_eq!(observed(&[], IndexSet::new()), ["hack-dev"]);
        assert!(observed(&["quiet"], IndexSet::new()).is_empty());
        assert!(observed(&["independent"], IndexSet::new()).is_empty());
    }
}
