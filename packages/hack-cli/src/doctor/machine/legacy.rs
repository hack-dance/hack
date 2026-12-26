//! Project checks for Compose input using the Native engine. Read the same
//! document for static diagnostics and never start a project or a builder.
mod backend;
mod data;
mod direct;
pub(super) use direct::review;
mod origins;
mod wrappers;
use super::*;
use crate::{
    launcher,
    native::{
        inventory::status::Builder,
        preflight::overview::{self, Overview},
    },
};

pub(super) struct Check<'a> {
    pub source: &'static str,
    project: &'a Project,
    name: String,
    config: Value,
    doc: Value,
    info: Overview,
    aliases: bool,
    settings_file: String,
    launcher: String,
    selector: String,
}

fn label<'a>(labels: &'a Value, key: &str) -> Option<&'a str> {
    if let Some(value) = labels.get(key) {
        return value.as_str();
    }
    labels
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find_map(|s| {
            let (k, v) = s.split_once('=')?;
            (k == key).then_some(v)
        })
}

/// Where the Native selection for this project came from.
pub(super) fn source(config: &Value) -> Option<&'static str> {
    Some(if settings::var("HACK_RUNTIME_BACKEND")? == "native" {
        "environment"
    } else if config.pointer("/runtime/engine").is_some() {
        "project"
    } else if config::configured_engine(None)?.is_some() {
        "global"
    } else {
        "default"
    })
}

impl<'a> Check<'a> {
    pub(super) fn prepare(
        project: &'a Project,
        start: &Path,
        exe: &Path,
        signal: &AtomicUsize,
    ) -> Option<Self> {
        let (compose, yaml) = Compose::parse(project, start)?;
        if project
            .dir
            .join("docker-compose.yml")
            .symlink_metadata()
            .ok()?
            .len()
            > 256 * 1024
        {
            return None;
        }
        let config = compose.settings;
        config::legacy::validate(&config).ok()?;
        let source = source(&config)?;
        if !settings::pending_candidate()
            && config::selected_engine(Some((&config, &project.root)))? != Engine::Native
        {
            return None;
        }
        let doc = serde_json::to_value(yaml).ok()?;
        let info = overview::read(project, &compose.name, &doc)?;
        if info.dependencies && config.get("lifecycle").is_some() {
            return None;
        }
        let settings_file = origins::display(&compose.name)?;
        let primary = config::compose_primary(project, &config, signal)?;
        let aliases =
            !crate::compose::project_aliases(&project.dir, primary.as_deref(), &config)?.is_empty();
        let launcher = launcher::display_name(exe)?;
        let selector = launcher::quote(project.root.to_str()?);
        if !project.unchanged() || selector.chars().any(char::is_control) {
            return None;
        }
        Some(Self {
            project,
            source,
            name: compose.name,
            config,
            doc,
            info,
            aliases,
            settings_file,
            launcher,
            selector,
        })
    }

    pub(super) fn observe(&self, audit: &mut Audit, signal: &AtomicUsize) {
        project::env_key(audit, &self.project.root, signal);
        if interrupted_exit(signal).is_some() {
            return;
        }
        integrity::observe(audit, self.project, &self.config, signal);
        self.backend(audit);
        data::observe(audit, &self.doc);
        self.emulation(audit);
        self.origins(audit, true);
        wrappers::observe(audit, &self.doc, self.aliases);
    }
}
