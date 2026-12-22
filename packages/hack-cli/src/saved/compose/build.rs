//! Build declarations remain in an ignored Compose extension. Saved
//! commands only consume the owned image references. Source paths are
//! never passed from a saved document to a host build.
use super::{
    generation::valid,
    source::{anchor, literal, relative, saved_path},
};
use hack_config_compiler::{acquisition::PullPolicy, model::Workload};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Declarations {
    pub version: u8,
    pub workloads: BTreeMap<String, Declaration>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Declaration {
    build: Source,
    #[serde(skip_serializing_if = "Option::is_none")]
    pull_policy: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Source {
    context: String,
    dockerfile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
}

pub(crate) fn paths(root: &Path, work: &Workload) -> Option<(String, String)> {
    let build = work.build.as_ref()?;
    if !relative(&build.dockerfile)
        || build.target.as_deref().is_some_and(|name| !valid(name))
        || !matches!(work.pull_policy, None | Some(PullPolicy::Build))
    {
        return None;
    }
    Some((anchor(root, &build.context)?, build.dockerfile.clone()))
}

pub(crate) fn tag(project: &str, service: &str) -> String {
    format!("{project}-{service}:latest")
}

impl Declaration {
    pub(crate) fn render(root: &Path, work: &Workload) -> Option<Self> {
        let (context, dockerfile) = paths(root, work)?;
        Some(Self {
            build: Source {
                context: context.replace('$', "$$"),
                dockerfile: dockerfile.replace('$', "$$"),
                target: work.build.as_ref()?.target.clone(),
            },
            pull_policy: work.pull_policy.as_ref().map(|_| "build".into()),
        })
    }
}

pub(super) fn compatible(doc: &Value, project: &str, root: &Path) -> bool {
    let Some(value) = doc.get("x-hack-native-build") else {
        return true;
    };
    let Ok(declarations) = Declarations::deserialize(value) else {
        return false;
    };
    if declarations.version != 1
        || declarations.workloads.is_empty()
        || serde_json::to_value(&declarations).ok().as_ref() != Some(value)
    {
        return false;
    }
    declarations.workloads.iter().all(|(name, source)| {
        let row = &doc["services"][name];
        valid(name)
            && row["image"] == tag(project, name)
            && row["pull_policy"] == "never"
            && source.pull_policy.as_deref().is_none_or(|p| p == "build")
            && source.build.target.as_deref().is_none_or(valid)
            && literal(&source.build.dockerfile).is_some_and(|s| relative(&s))
            && saved_path(root, &source.build.context).is_some()
    })
}
