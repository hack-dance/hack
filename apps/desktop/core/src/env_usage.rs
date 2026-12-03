//! Which services declare a stored env key, read from the project's native
//! config file. A service declares `environment.<VAR>: { "env_ref": "KEY" }`
//! to take the stored value of `KEY`; values never live in the file.
//!
//! Read-only: this never writes the file. A legacy Compose-only project has
//! no native file and gives `None` (its Compose `environment:` is not read
//! here), so callers can tell "not declared" from "not known".

use std::collections::BTreeMap;
use std::path::Path;

const PROJECT: &str = ".hack/hack.project.json";
const CONFIG: &str = ".hack/hack.config.json";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvUsage {
    /// Checkout-relative path of the file read.
    pub file: String,
    /// Every service the file defines, sorted.
    pub services: Vec<String>,
    /// Stored key → (service, variable name in that service), sorted.
    pub by_key: BTreeMap<String, Vec<Declaration>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Declaration {
    pub service: String,
    pub var: String,
}

impl Declaration {
    /// The path an `env_ref` for this declaration sits at.
    #[must_use]
    pub fn path(&self) -> String {
        format!("services.{}.environment.{}", self.service, self.var)
    }
}

impl EnvUsage {
    /// The declarations that take `key`.
    #[must_use]
    pub fn of(&self, key: &str) -> &[Declaration] {
        self.by_key.get(key).map_or(&[], Vec::as_slice)
    }

    /// Every service in the file with the paths where it declares `key`:
    /// none, one, or several when it takes the key under more than one
    /// variable name.
    #[must_use]
    pub fn by_service(&self, key: &str) -> Vec<(String, Vec<String>)> {
        self.services
            .iter()
            .map(|service| {
                let paths = self
                    .of(key)
                    .iter()
                    .filter(|d| &d.service == service)
                    .map(Declaration::path)
                    .collect();
                (service.clone(), paths)
            })
            .collect()
    }
}

/// Parse a native config document. `None` when it is not one: no
/// `services` object (a legacy `hack.config.json` holds settings only).
#[must_use]
pub fn parse(file: &str, text: &str) -> Option<EnvUsage> {
    let doc: serde_json::Value = serde_json::from_str(text).ok()?;
    let services = doc.get("services")?.as_object()?;
    let mut usage = EnvUsage {
        file: file.to_owned(),
        services: services.keys().cloned().collect(),
        by_key: BTreeMap::new(),
    };
    for (service, workload) in services {
        let Some(env) = workload.get("environment").and_then(|e| e.as_object()) else {
            continue;
        };
        for (var, value) in env {
            if let Some(key) = value.get("env_ref").and_then(|k| k.as_str()) {
                usage
                    .by_key
                    .entry(key.to_owned())
                    .or_default()
                    .push(Declaration {
                        service: service.clone(),
                        var: var.clone(),
                    });
            }
        }
    }
    usage.services.sort();
    for list in usage.by_key.values_mut() {
        list.sort();
    }
    Some(usage)
}

/// Read the checkout's native config file, if it has one. Like the CLI's
/// input selection: `.hack/hack.project.json` when it exists, otherwise a
/// `.hack/hack.config.json` with an own `schema_version` key (without it,
/// that file is the legacy settings file).
#[must_use]
pub fn read(root: &Path) -> Option<EnvUsage> {
    if root.join(PROJECT).exists() {
        let text = std::fs::read_to_string(root.join(PROJECT)).ok()?;
        return parse(PROJECT, &text);
    }
    let text = std::fs::read_to_string(root.join(CONFIG)).ok()?;
    schema_versioned(&text)
        .then(|| parse(CONFIG, &text))
        .flatten()
}

fn schema_versioned(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|doc| doc.as_object().map(|o| o.contains_key("schema_version")))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"{
      "schema_version": 1,
      "services": {
        "web": { "image": "web", "environment": { "MODE": { "env_ref": "APP_MODE" } } },
        "api": {
          "image": "api",
          "environment": {
            "APP_MODE": { "env_ref": "APP_MODE" },
            "API_TOKEN": { "env_ref": "API_TOKEN" },
            "PORT": { "literal": "3000" }
          }
        },
        "worker": { "image": "worker" }
      }
    }"#;

    #[test]
    fn env_refs_map_keys_to_the_services_that_take_them() {
        let usage = parse(".hack/hack.project.json", DOC).expect("native");
        assert_eq!(usage.services, ["api", "web", "worker"]);
        let modes: Vec<_> = usage.of("APP_MODE").iter().map(Declaration::path).collect();
        assert_eq!(
            modes,
            [
                "services.api.environment.APP_MODE",
                "services.web.environment.MODE"
            ]
        );
        assert_eq!(usage.of("API_TOKEN").len(), 1);
        // A literal is a value in the file, not a stored key.
        assert!(usage.of("PORT").is_empty());
        assert!(usage.of("LOG_LEVEL").is_empty());
    }

    #[test]
    fn a_service_taking_a_key_twice_lists_both_paths() {
        let usage = parse(
            ".hack/hack.project.json",
            r#"{ "services": {
              "api": { "environment": {
                "DATABASE_URL": { "env_ref": "DB_URL" },
                "MIGRATION_DATABASE_URL": { "env_ref": "DB_URL" } } },
              "web": {} } }"#,
        )
        .expect("native");
        assert_eq!(
            usage.by_service("DB_URL"),
            [
                (
                    "api".to_owned(),
                    vec![
                        "services.api.environment.DATABASE_URL".to_owned(),
                        "services.api.environment.MIGRATION_DATABASE_URL".to_owned()
                    ]
                ),
                ("web".to_owned(), vec![])
            ]
        );
    }

    #[test]
    fn a_config_file_is_native_only_with_schema_version() {
        let root = std::env::temp_dir().join(format!("hack-env-usage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".hack")).unwrap();
        let services = r#""services": { "api": { "environment": { "A": { "env_ref": "A" } } } }"#;
        std::fs::write(root.join(CONFIG), format!("{{ {services} }}")).unwrap();
        assert_eq!(read(&root), None, "no schema_version: the legacy file");
        std::fs::write(
            root.join(CONFIG),
            format!("{{ \"schema_version\": 1, {services} }}"),
        )
        .unwrap();
        assert_eq!(read(&root).expect("native").file, CONFIG);
        std::fs::write(root.join(PROJECT), format!("{{ {services} }}")).unwrap();
        assert_eq!(
            read(&root).expect("native").file,
            PROJECT,
            "the project file wins"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_settings_only_or_broken_file_is_not_native() {
        assert_eq!(
            parse(".hack/hack.config.json", r#"{ "dev_host": "x" }"#),
            None
        );
        assert_eq!(parse(".hack/hack.config.json", "{ not json"), None);
    }
}
