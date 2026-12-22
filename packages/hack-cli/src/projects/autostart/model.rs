//! Reuse a running project only if every default service and required
//! dependency was observed. A completed initializer counts only on exit 0.
use crate::settings;
use serde_json::Value;
use std::{collections::BTreeSet, fs, path::Path};

#[derive(PartialEq, Eq)]
pub struct Model {
    pub name: String,
    required: BTreeSet<String>,
    completed: BTreeSet<String>,
}
fn plain(root: &Path) -> Option<()> {
    for item in fs::read_dir(root).ok()? {
        let name = item.ok()?.file_name();
        let name = name.to_str()?;
        if matches!(name, ".env" | "hack.env.json")
            || name.starts_with(".env.")
            || name.starts_with("hack.env.") && name.ends_with(".yaml")
        {
            return None;
        }
    }
    Some(())
}

impl Model {
    pub fn read(project: &crate::project::Project, config: &Value, doc: &Value) -> Option<Self> {
        plain(&project.root)?;
        plain(&project.dir)?;
        let name = [&doc["name"], &config["name"]]
            .into_iter()
            .filter_map(Value::as_str)
            .map(settings::trim)
            .find(|s| !s.is_empty())
            .or_else(|| project.root.file_name()?.to_str())?;
        if name.contains(['$', '\0']) {
            return None;
        }
        Self::from_doc(name, doc)
    }
    fn from_doc(name: &str, doc: &Value) -> Option<Self> {
        let services = doc["services"].as_object()?;
        let mut completed = BTreeSet::new();
        let mut required = BTreeSet::new();
        let mut queue = Vec::new();
        for (name, item) in services {
            if item.get("scale").is_some() || item["deploy"].get("replicas").is_some() {
                return None;
            }
            if let Some(deps) = item["depends_on"].as_object() {
                for (target, dep) in deps {
                    if dep["condition"] == "service_completed_successfully"
                        && services.contains_key(target)
                    {
                        completed.insert(target.clone());
                    }
                }
            }
            if let Some(value) = item.get("profiles") {
                let list = value.as_array()?;
                if !list
                    .iter()
                    .all(|v| v.as_str().is_some_and(|s| !s.contains('$')))
                {
                    return None;
                }
                if !list.is_empty() {
                    continue;
                }
            }
            queue.push(name.as_str())
        }
        while let Some(service) = queue.pop() {
            if !required.insert(service.to_owned()) {
                continue;
            }
            match services.get(service)?.get("depends_on") {
                None => {}
                Some(Value::Array(names)) => {
                    for name in names {
                        queue.push(name.as_str()?)
                    }
                }
                Some(Value::Object(deps)) => {
                    for (name, dep) in deps {
                        if dep["required"] != false {
                            queue.push(name)
                        }
                    }
                }
                _ => return None,
            }
        }
        Some(Self {
            name: name.to_owned(),
            required,
            completed,
        })
    }
    pub fn running(&self, text: &str) -> Option<bool> {
        let mut live = false;
        let mut observed = BTreeSet::new();
        for row in text.trim().lines().filter(|line| !line.is_empty()) {
            let mut fields = row.split('|');
            let name = fields.next().filter(|s| !s.is_empty())?;
            let status = fields.next().filter(|s| !s.is_empty())?;
            let code = fields.next().filter(|s| !s.is_empty())?;
            if fields.next().is_some() {
                return None;
            }
            match status {
                "running" => live = true,
                "exited" if code == "0" && self.completed.contains(name) => {}
                _ => return Some(false),
            }
            observed.insert(name);
        }
        if observed.is_empty() {
            return None;
        }
        Some(live && self.required.iter().all(|s| observed.contains(s.as_str())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn completion_requires_the_transitive_dependency_and_running_primary() {
        let mut doc = json!({"services":{
            "api":{"depends_on":{"seed":{"condition":"service_completed_successfully"},"extra":{"required":false}}},
            "seed":{"profiles":["manual"],"depends_on":["db"]},
            "db":{"profiles":["manual"]},"extra":{"profiles":["optional"]}}});
        let model = Model::from_doc("app", &doc).unwrap();
        assert_eq!(
            model.running("api|running|0\nseed|exited|0\ndb|running|0"),
            Some(true)
        );
        assert_eq!(model.running("api|running|0\nseed|exited|0"), Some(false));
        assert_eq!(
            model.running("api|running|0\nseed|exited|2\ndb|running|0"),
            Some(false)
        );
        assert_eq!(model.running("api|running|0|extra"), None);
        assert_eq!(model.running(""), None);
        doc["services"]["api"]["deploy"] = json!({"replicas":2});
        assert!(Model::from_doc("app", &doc).is_none())
    }
}
