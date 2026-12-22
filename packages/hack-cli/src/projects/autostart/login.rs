//! A login child gets its target from one trusted registration. Neither
//! command-line paths nor an old copy of the marker authorize a mutation.
use super::{Global, change, trust};
use crate::{
    cli::Invocation,
    project::{REGISTRY_LIMIT, registration, registry},
    saved::Record,
    settings,
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicUsize,
};
type Reason = &'static str;
const CHANGED: Reason = "target_changed";

pub(crate) struct Login {
    home: PathBuf,
    root: PathBuf,
    id: String,
    repo: PathBuf,
    branch: Option<String>,
    target: Value,
}
impl Login {
    pub fn select(cmd: &Invocation, signal: &AtomicUsize) -> Result<Self, Reason> {
        let home = PathBuf::from(settings::var("HOME").ok_or(CHANGED)?);
        if trust::service_path(&home).filter(|s| !s.is_empty()) != settings::var("PATH")
            || settings::var("PATH").is_none_or(|s| s.is_empty())
        {
            return Err("executable_path_untrusted");
        }
        if [
            "DOCKER_HOST",
            "DOCKER_CONTEXT",
            "DOCKER_CONFIG",
            "COMPOSE_FILE",
            "COMPOSE_PROFILES",
            "COMPOSE_ENV_FILES",
            "COMPOSE_PROJECT_NAME",
            "HACK_GLOBAL_CONFIG_PATH",
            "HACK_RUNTIME_BACKEND",
        ]
        .iter()
        .any(|name| std::env::var_os(name).is_some())
        {
            return Err("docker_config_untrusted");
        }
        let root = registration::home().ok_or(CHANGED)?;
        if settings::home().as_ref() != Some(&root)
            || root.canonicalize().ok().as_ref() != Some(&root)
        {
            return Err(CHANGED);
        }
        let mut this = Self {
            home,
            root,
            id: settings::var("HACK_AUTOSTART_PROJECT_ID")
                .filter(|v| !v.is_empty() && v.encode_utf16().count() <= 128)
                .ok_or(CHANGED)?,
            repo: PathBuf::from(cmd.value("path").ok_or(CHANGED)?),
            branch: cmd.value("branch").map(str::to_owned),
            target: Value::Null,
        };
        this.target = this.observed()?;
        this.validate(signal)?;
        Ok(this)
    }
    fn registry(root: &Path) -> Result<(Record, Value), Reason> {
        let record =
            Record::registry(&root.join("projects.json"), REGISTRY_LIMIT).ok_or(CHANGED)?;
        let data = hack_config_compiler::read_document(record.contents()).map_err(|_| CHANGED)?;
        if data["version"] != 1
            || registry::entries(&data).count() != data["projects"].as_array().ok_or(CHANGED)?.len()
        {
            return Err(CHANGED);
        }
        Ok((record, data))
    }
    fn registered<'a>(data: &'a Value, id: &str) -> Result<&'a Value, Reason> {
        let mut found = registry::entries(data).filter(|(row, _)| row["id"] == id);
        let (row, _) = found.next().ok_or(CHANGED)?;
        if found.next().is_some() || row.get("autostartRequiresReview").is_some() {
            return Err(CHANGED);
        }
        Ok(row)
    }

    // The parent checks the registered checkout before validating the
    // service PATH, branch or pause state. This read can only refuse a
    // launch. It must never authorize a project or run a provider.
    pub(crate) fn authored_checkout(signal: &AtomicUsize) -> Option<()> {
        let root = registration::home()?;
        if settings::home()? != root || root.canonicalize().ok()? != root {
            return None;
        }
        let id = settings::var("HACK_AUTOSTART_PROJECT_ID")
            .filter(|v| !v.is_empty() && v.encode_utf16().count() <= 128)?;
        let mut tree = trust::Tree::new(signal, false);
        let entry = tree.path(&root.join("projects.json"))?;
        if !entry.complete || !entry.info.is_file() {
            return None;
        }
        let (record, data) = Self::registry(&root).ok()?;
        let row = Self::registered(&data, &id).ok()?;
        trust::policy::authored(row, signal)?;
        record.registry_unchanged()?;
        tree.finish()
    }

    fn observed(&self) -> Result<Value, Reason> {
        let (record, data) = Self::registry(&self.root)?;
        if Global::read(&data).ok_or(CHANGED)?.paused {
            return Err("global_paused");
        }
        let row = Self::registered(&data, &self.id)?;
        let marker = &row["autostart"];
        if !change::valid_marker(marker) || marker["paused"] != false {
            return Err("paused");
        }
        if self.repo != Path::new(row["repoRoot"].as_str().ok_or(CHANGED)?)
            || marker["branch"].as_str() != self.branch.as_deref()
        {
            return Err(CHANGED);
        }
        record.registry_unchanged().ok_or(CHANGED)?;
        Ok(row.clone())
    }
    pub fn current(&self) -> Result<(), Reason> {
        let now = self.observed()?;
        if ["projectDir", "projectDirName", "autostart"]
            .iter()
            .any(|k| now[k] != self.target[k])
        {
            return Err(CHANGED);
        }
        Ok(())
    }
    pub fn matches(&self, project: &crate::project::Project, branch: Option<&str>) -> bool {
        self.repo == project.root
            && self.target["projectDir"].as_str() == project.dir.to_str()
            && self.branch.as_deref() == branch
    }
    pub fn validate(&self, signal: &AtomicUsize) -> Result<(), Reason> {
        if let Some(reason) = trust::refusal(&self.home, signal) {
            return Err(reason);
        }
        trust::policy::project(&self.target, &self.root, signal)?;
        self.current()
    }
    pub fn tls(&self, source: &Path, target: &str, signal: &AtomicUsize) -> bool {
        let dir = self.root.join("caddy/pki");
        let ca = dir.join("caddy-local-authority.crt");
        let bundle = dir.join("caddy-host-trust-bundle.pem");
        let auth = |file: &Path| trust::certificate(file, signal);
        auth(&ca).is_some()
            && match target {
                "/etc/hack/ca/caddy-local-authority.crt" => source == ca,
                "/etc/hack/ca/trust-bundle.pem" => source == bundle && auth(&bundle).is_some(),
                _ => false,
            }
    }
}
