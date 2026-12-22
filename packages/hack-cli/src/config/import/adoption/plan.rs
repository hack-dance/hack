use super::*;
use std::path::PathBuf;

pub(super) struct Plan {
    pub root: PathBuf,
    pub deadline: Option<std::time::Instant>,
    pub layout: storage::Plan,
    pub candidate: Value,
    pub fields: Vec<Field>,
}
pub(super) struct Selection {
    pub plan: Plan,
    pub inputs: acquire::Sources,
    folders: layout::Layout,
}
impl Selection {
    pub fn select(root: &Path) -> Result<Option<Self>, &'static str> {
        let Some(folders) = layout::Layout::select(root)? else {
            return Ok(None);
        };
        let inputs = acquire::Sources::read(root).map_err(|_| UNAVAILABLE)?;
        let Some(plan) = Plan::map(root, &inputs.config.text, &inputs.compose.text)? else {
            return Ok(None);
        };
        if folders.check(root).is_none() {
            return Ok(None);
        }
        let selected = Self {
            plan,
            inputs,
            folders,
        };
        selected.fresh().ok_or(UNAVAILABLE)?;
        Ok(Some(selected))
    }
    pub fn fresh(&self) -> Option<()> {
        let root = &self.plan.root;
        self.folders.check(root)?;
        self.inputs.fresh(root).then_some(())?;
        self.folders.check(root)
    }
}
impl Plan {
    pub fn map(root: &Path, config: &str, compose: &str) -> Result<Option<Self>, &'static str> {
        let mapping::Inputs {
            cfg,
            doc,
            mut output,
            mut fields,
        } = mapping::common(config, compose).map_err(|_| UNAVAILABLE)?;
        // These families require the proof of the source files, image or
        // ingress claims before an inventory is meaningful. Decide that once.
        if doc.get("configs").is_some()
            || doc.get("secrets").is_some()
            || doc["services"]
                .as_object()
                .is_some_and(|services| services.values().any(|v| v.get("build").is_some()))
        {
            return Ok(None);
        }
        if !network::map(&doc, &mut output, &mut fields) {
            if doc["networks"].get("hack-dev").is_some() {
                return Ok(None);
            }
            return Err(UNAVAILABLE);
        }
        let Some(layout) = storage::Plan::read(&cfg, &doc) else {
            if doc["services"]
                .as_object()
                .is_some_and(|services| services.values().any(|s| s.get("volumes").is_some()))
            {
                return Ok(None);
            }
            return Err(UNAVAILABLE);
        };
        if cfg["dev_host"].as_str().is_some_and(|v| !v.is_empty()) && cfg.get("worktree").is_none()
        {
            return Err(STORAGE);
        }
        layout.project(&mut output, &mut fields);
        let fields = fields.sorted();
        if fields.iter().any(|f| f.status == "refused") {
            return Err(UNAVAILABLE);
        }
        if output.get("jobs").is_some()
            && ["profiles", "networks", "environment"]
                .iter()
                .any(|k| output.get(*k).is_some())
        {
            return Err(UNAVAILABLE);
        }
        ordered(&output).ok_or(UNAVAILABLE)?;
        Ok(Some(Self {
            root: root.into(),
            deadline: None,
            layout,
            candidate: output,
            fields,
        }))
    }
    pub fn custom(&self) -> bool {
        self.candidate.get("networks").is_some()
    }
    pub fn networks(&self) -> BTreeMap<&str, bool> {
        if let Some(raw) = self.candidate["networks"].as_object() {
            raw.iter()
                .map(|(key, n)| (key.as_str(), n["internal"] == true))
                .collect()
        } else {
            BTreeMap::from([("default", false)])
        }
    }
    pub fn attachments(&self, service: &str) -> Option<BTreeMap<&str, Vec<String>>> {
        if !self.custom() {
            return Some(BTreeMap::from([("default", vec![])]));
        }
        self.candidate["services"][service]["networks"]
            .as_object()?
            .iter()
            .map(|(k, v)| {
                Some((
                    k.as_str(),
                    serde_json::from_value(v["aliases"].clone()).ok()?,
                ))
            })
            .collect()
    }
    pub fn eligible(&self) -> bool {
        let needs_readiness = self.candidate["services"].as_object().is_some_and(|s| {
            s.values()
                .any(|v| v.get("depends_on").is_some() || v.get("readiness").is_some())
        });
        self.candidate.get("profiles").is_none() && !(self.networks().len() > 1 && needs_readiness)
    }
}

// A missing, cyclic or ill-typed dependency has no retained start order.
// Use an explicit work stack so a long valid chain does not exhaust the CLI.
fn ordered(candidate: &Value) -> Option<Vec<&str>> {
    let mut nodes = BTreeMap::new();
    for group in ["services", "jobs"] {
        if let Some(items) = candidate[group].as_object() {
            for (name, spec) in items {
                if nodes
                    .insert(name.as_str(), (group == "jobs", spec))
                    .is_some()
                {
                    return None;
                }
            }
        }
    }
    let mut result = Vec::new();
    let mut active = BTreeSet::new();
    let mut done = BTreeSet::new();
    for &name in nodes.keys() {
        let mut stack = vec![(name, false)];
        while let Some((key, post)) = stack.pop() {
            if post {
                active.remove(key);
                done.insert(key);
                result.push(key);
                continue;
            }
            if done.contains(key) {
                continue;
            }
            if !active.insert(key) {
                return None;
            }
            stack.push((key, true));
            if let Some(deps) = nodes.get(key)?.1.get("depends_on") {
                let mut seen = BTreeSet::new();
                for edge in deps.as_array()?.iter().rev() {
                    let dep = edge.get("job").or_else(|| edge.get("service"))?.as_str()?;
                    let (job, target) = nodes.get(dep)?;
                    if !seen.insert(dep)
                        || *job != (edge["condition"] == "completed")
                        || edge["condition"] == "ready" && target.get("readiness").is_none()
                    {
                        return None;
                    }
                    stack.push((dep, false));
                }
            }
        }
    }
    Some(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retained_order_requires_a_closed_graph_and_the_right_target_kind() {
        let mut input = json!({"services":{
            "api":{"depends_on":[{"job":"load","condition":"completed"}]},
            "db":{"readiness":{"kind":"exec"}}
        },"jobs":{"load":{"depends_on":[{"service":"db","condition":"ready"}]}}});
        assert_eq!(ordered(&input), Some(vec!["db", "load", "api"]));
        input["services"]["db"]["depends_on"] = json!([{"condition":"started","service":"api"}]);
        assert!(ordered(&input).is_none());
        input["services"]["db"] = json!({});
        assert!(ordered(&input).is_none());
        input["jobs"]["load"] = json!({});
        input["services"]["api"]["depends_on"] = json!([{"condition":"ready","service":"load"}]);
        assert!(ordered(&input).is_none());
        input["services"]["api"]["depends_on"] =
            json!([{"condition":"started","service":"missing"}]);
        assert!(ordered(&input).is_none());
    }
}
