//! Engine selection for a home-wide operation that still honors the
//! invoking checkout. An explicit backend bypasses project discovery.
use super::{Engine, selected_engine};
use crate::{
    inputs::{self, Authored, absent},
    project::Project,
    settings,
};
use std::env;

pub fn current_engine() -> Option<Engine> {
    if matches!(
        settings::var("HACK_RUNTIME_BACKEND")?.as_str(),
        "native" | "compose"
    ) {
        return selected_engine(None);
    }
    let cwd = env::current_dir().ok()?;
    for root in cwd.ancestors() {
        let dir = root.join(".hack");
        if !absent(&dir.join(".internal/legacy-compose-adoption-v1"))
            || !absent(&root.join(".dev/docker-compose.yml"))
        {
            return None;
        }
        let compose = dir.join("docker-compose.yml");
        let config = dir.join("hack.config.json");
        let authored = !absent(&dir.join("hack.project.json"));
        if !authored && absent(&compose) && absent(&config) {
            continue;
        }
        let project = Project::exact(root, &dir)?;
        if let Some(input) = Authored::select(&project, &cwd) {
            let doc = hack_config_compiler::read_document(input.text.as_bytes()).ok()?;
            doc.as_object()?;
            let selected = selected_engine(Some((&doc, root)))?;
            return input.unchanged().then_some(selected);
        }
        if authored || !absent(&dir.join("hack.toml")) {
            return None;
        }
        let settings = match inputs::document(&config)? {
            Some(text) => serde_json::from_str(&text).ok()?,
            None => serde_json::Value::Object(Default::default()),
        };
        if settings.as_object()?.contains_key("schema_version") {
            return None;
        }
        // A settings file alone, including the user's global config, does
        // not select a legacy project. Discovery continues up the tree.
        if absent(&compose) {
            continue;
        }
        if !compose.symlink_metadata().ok()?.is_file()
            || (settings::pending_candidate() && settings.pointer("/runtime/engine").is_none())
        {
            // Only the full engine selector can inventory a legacy project's
            // Docker data before defaulting a candidate to its native home.
            return None;
        }
        let engine = selected_engine(Some((&settings, root)))?;
        return project.unchanged().then_some(engine);
    }
    selected_engine(None)
}
