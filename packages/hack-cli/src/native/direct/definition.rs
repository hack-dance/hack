//! Input selection is shared by lifecycle commands, status and rechecks.
use super::{Client, Compose, Invocation, Project, prepare};
use crate::inputs::absent;
use serde_json::Value;
use std::path::Path;

pub(super) enum Definition {
    Legacy(Compose),
    #[cfg(direct_authored)]
    Authored {
        name: String,
        doc: Value,
    },
}

pub(super) fn settings(project: &Project, start: &Path) -> Option<Value> {
    #[cfg(direct_authored)]
    if let Some(file) = crate::inputs::Authored::select(project, start) {
        let doc = hack_config_compiler::read_document(file.text.as_bytes()).ok()?;
        file.unchanged().then_some(doc)
    } else {
        Compose::settings(project, start)
    }
    #[cfg(not(direct_authored))]
    Compose::settings(project, start)
}

pub(super) fn authored(doc: &Value) -> bool {
    cfg!(direct_authored) && doc.get("schema_version").is_some()
}

impl Definition {
    pub(super) fn read(cmd: &Invocation, project: &Project) -> Option<Self> {
        let start = project.origin(cmd);
        #[cfg(direct_authored)]
        if let Some(file) = crate::inputs::Authored::select(project, start) {
            let doc = hack_config_compiler::read_document(file.text.as_bytes()).ok()?;
            crate::inputs::import_budget(&doc)?;
            let name = doc.get("name")?.as_str()?.to_owned();
            return file.unchanged().then_some(Self::Authored { name, doc });
        }
        let compose = Compose::read(project, start)?;
        prepare::ordinary(&compose.settings)?;
        Some(Self::Legacy(compose))
    }

    pub(super) fn legacy(&self) -> Option<&Compose> {
        match self {
            Self::Legacy(compose) => Some(compose),
            #[cfg(direct_authored)]
            Self::Authored { .. } => None,
        }
    }
    // A retained file store can be inside any checkout bind. Never try
    // another engine with those inputs, even before the first VM exists.
    pub(super) fn reject_host_inputs(
        &self,
        project: &Project,
        cmd: &Invocation,
    ) -> Option<std::io::Result<std::process::ExitCode>> {
        if !self.legacy()?.retained_file_store() {
            return None;
        }
        if super::input::document(project)
            .and_then(|(_, doc)| super::input::guest_inputs(project, &doc))
            .is_some()
        {
            return None;
        }
        Some(crate::output::closed(
            cmd.flag("json"),
            "Native cannot verify guest-only inputs while an encrypted file store is configured. Check mounts, builds, env_file and .hack/.env in every profile.",
        ))
    }

    pub(super) fn local_plan(&self, project: &Project) -> Option<super::directories::Plan> {
        match self.legacy() {
            None => Some(super::directories::Plan::default()),
            Some(compose) => super::directories::Plan::read(project, &compose.settings),
        }
    }

    pub(super) fn name(&self) -> &str {
        match self {
            Self::Legacy(compose) => &compose.name,
            #[cfg(direct_authored)]
            Self::Authored { name, .. } => name,
        }
    }
    pub(super) fn config(&self) -> &Value {
        match self {
            Self::Legacy(compose) => &compose.settings,
            #[cfg(direct_authored)]
            Self::Authored { doc, .. } => doc,
        }
    }
    pub(super) fn fresh(
        &self,
        client: &Client<'_>,
        build: Option<&prepare::BuildPlan>,
    ) -> Option<()> {
        if let Some(compose) = self.legacy() {
            return prepare::fresh_inputs(client.project, client.home, compose, build);
        }
        if !absent(&client.project.dir.join("native"))
            || [
                "HACK_NATIVE_ADAPTATION",
                "HACK_NATIVE_DEPENDENCIES",
                "HACK_NATIVE_INTERNAL_HOSTS",
                "HACK_COMPOSE_STARTUP_TIMEOUT_MS",
            ]
            .iter()
            .any(|k| std::env::var_os(k).is_some())
            || crate::config::timeout_over_cap(self.config(), false).is_some()
        {
            return None;
        }
        prepare::https_for(client.project, client.home, self.name())?;
        Some(())
    }
    pub(super) fn runs(&self) -> &'static str {
        if self.legacy().is_some() {
            ".internal/native-runs"
        } else {
            ".internal/native-authored-runs"
        }
    }
}
