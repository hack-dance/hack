//! Keep Compose interpolation, hooks, and generated delivery variables separate.
use super::{
    Error,
    client::PROTOCOL,
    docker,
    managed::{self, Values},
    target::Selection,
};
use crate::{
    cli::Invocation,
    inputs, output,
    process::{Task, interrupted_exit},
    settings,
};
use sha2::{Digest, Sha256};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
    sync::atomic::AtomicUsize,
    time::Duration,
};
use zeroize::Zeroizing;

const CHANGED: &str = "The selected environment or a Compose input changed while this command was running. Check the project and try again.";
const FIX: &str = "A service receives an external secret reference in its environment only. Hack never gives the value to Compose to substitute into a Compose file. Remove the use from the Compose file, or store the variable as an ordinary or encrypted value. No provider was contacted and nothing was started.";

fn changed() -> Error {
    Error::Closed("E_ENV_SOURCE_UNAVAILABLE", CHANGED)
}
fn listed<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let mut items = names.into_iter().collect::<Vec<_>>();
    items.sort_by(|a, b| output::locale_cmp(a, b));
    items.dedup();
    items.join(", ")
}
fn mentions(text: &str, name: &str) -> bool {
    let unescaped = text
        .replace(&["$$", name].concat(), "")
        .replace(&["$$", "{", name].concat(), "");
    unescaped
        .split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .any(|word| word == name)
}
fn controls(key: &str) -> bool {
    ["DOCKER_", "COMPOSE_", "BUILDKIT_", "BUILDX_", "HACK_"]
        .iter()
        .any(|p| key.starts_with(p))
        || PROTOCOL.transport.iter().any(|k| k == key)
}
type Answers = BTreeMap<String, Zeroizing<String>>;
#[derive(Default)]
pub(super) struct Delivery {
    digest: Option<[u8; 32]>,
    approved: OnceCell<Answers>,
}
impl Selection {
    fn scopes(&self) -> Vec<&str> {
        let mut scopes = self
            .environment
            .reference_scopes()
            .filter(|scope| *scope != "host" || self.compose.services.iter().any(|s| s == "host"))
            .collect::<Vec<_>>();
        scopes.sort_by(|a, b| output::locale_cmp(a, b));
        scopes
    }
    fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.scopes()
            .into_iter()
            .flat_map(|scope| self.environment.references(scope).into_iter().flatten())
            .map(|(k, v)| (k.as_str(), v.as_str()))
    }
    /// Validate omissions on read-only commands too. Defer the actual
    /// provider read until the command can stay in this process.
    pub(super) fn plan_delivery(
        &mut self,
        cmd: &Invocation,
        signal: &AtomicUsize,
    ) -> Result<(), Error> {
        let names = self.entries().map(|e| e.0).collect::<BTreeSet<_>>();
        let settings = listed(names.iter().copied().filter(|name| controls(name)));
        if !settings.is_empty() {
            return Err(Error::Usage(format!(
                "Refusing to use {settings}: a setting that Docker, Compose or Hack reads cannot come from an external reference. No provider was contacted and nothing was started."
            )));
        }
        if !matches!(cmd.path.as_str(), "up" | "restart" | "run") {
            return Ok(());
        }
        if self.yaml.get("include").is_some()
            && self.environment.references("host").is_some()
            && !self.compose.services.iter().any(|s| s == "host")
        {
            return Err(Error::Usage("The host scope has a reference and the included Compose files could define a service named host. Select a dedicated service scope or store an ordinary or encrypted value. No provider was contacted and nothing was started.".into()));
        }
        if let Some(helpers) = self
            .compose
            .settings
            .pointer("/lifecycle/sharedHelpers")
            .and_then(|v| v.as_array())
        {
            let conflicts = listed(
                helpers
                    .iter()
                    .flat_map(|v| {
                        v.get("upstreamEnv")
                            .and_then(|s| s.as_str())
                            .into_iter()
                            .chain(
                                v.get("env")
                                    .and_then(|keys| keys.as_array())
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|key| key.as_str()),
                            )
                    })
                    .filter(|k| {
                        names.contains(k) || self.environment.host_references().any(|n| n == *k)
                    }),
            );
            if !conflicts.is_empty() {
                return Err(Error::Usage(format!(
                    "Refusing to use {conflicts}: the project config names a shared host helper input. Host processes do not receive external secret references yet. No provider was contacted and nothing was started."
                )));
            }
        }
        if names.is_empty() {
            return Ok(());
        }
        if std::env::var_os("HACK_AUTOSTART_LOGIN").is_some_and(|v| !v.is_empty()) {
            return Err(Error::Reported(
                "E_ENV_SOURCE_UNAVAILABLE",
                format!(
                    "Cannot supply {} during an unattended start.",
                    listed(names)
                ),
            ));
        }
        self.delivery.digest = Some(self.probe_delivery(signal).map_err(|problem| {
            Error::Usage(format!(
                "hack {} cannot deliver external secret references here: {problem}. {FIX}",
                cmd.path
            ))
        })?);
        Ok(())
    }
    pub(super) fn warn_host(&self) {
        let names = listed(self.environment.host_references());
        if !names.is_empty() {
            output::diagnostic(&format!(
                "Lifecycle commands and other host processes of this project do not receive external secret references yet. Hack sets {names} to an empty string in their environment."
            ));
        }
    }
    fn probe_delivery(&self, signal: &AtomicUsize) -> Result<[u8; 32], String> {
        let names = self
            .entries()
            .map(|(name, _)| name)
            .collect::<BTreeSet<_>>();
        let unknown = || {
            format!(
                "Hack could not confirm that the project's Compose files do not use {} themselves",
                listed(names.iter().copied())
            )
        };
        let used = || {
            format!(
                "the project's Compose files use one of {} themselves, or name a HACK_ENV_* variable",
                listed(names.iter().copied())
            )
        };
        let dir = &self.project.dir;
        let compose = dir.join("docker-compose.yml");
        let text = inputs::document(&compose).flatten().ok_or_else(unknown)?;
        let dotenv = inputs::document(&dir.join(".env")).ok_or_else(unknown)?;
        let config = inputs::document(&dir.join("hack.config.json")).ok_or_else(unknown)?;
        let content = format!("{text}\n{}", dotenv.as_deref().unwrap_or_default());
        if content.contains("HACK_ENV_") {
            return Err("the Compose file or its .env names a HACK_ENV_* variable".into());
        }
        if names.iter().any(|name| mentions(&content, name)) {
            return Err(used());
        }
        if self.yaml.get("include").is_some()
            || self.scopes().iter().any(|scope| {
                *scope != "global" && !self.compose.services.iter().any(|s| s == scope)
            })
            || ["COMPOSE_FILE", "COMPOSE_ENV_FILES"].iter().any(|key| {
                self.globals.get(*key).is_some_and(|v| !v.trim().is_empty())
                    || settings::var(key).is_none_or(|v| !v.is_empty())
            })
        {
            return Err(unknown());
        }
        let mut probe = docker::command();
        probe
            .current_dir(dir)
            .envs(&self.globals)
            .args(["compose", "--project-directory"])
            .arg(dir)
            .args(["--profile", "*", "-f"])
            .arg(&compose)
            .args(["config", "--variables", "--format", "json"]);
        let result = Task::capture_bounded(
            &mut probe,
            &[],
            signal,
            Duration::from_secs(20),
            1 << 20,
            65536,
        )
        .map_err(|_| unknown())?;
        if !result.status.success() {
            return Err(unknown());
        }
        let vars: serde_json::Value =
            serde_json::from_slice(&result.stdout).map_err(|_| unknown())?;
        if vars
            .as_object()
            .ok_or_else(unknown)?
            .keys()
            .any(|key| names.contains(key.as_str()) || key.starts_with("HACK_ENV_"))
        {
            return Err(used());
        }
        let mut digest = Sha256::new();
        for doc in [
            Some(self.source_text(&text).ok_or_else(unknown)?),
            dotenv.as_deref(),
            config.as_deref(),
        ] {
            digest.update([u8::from(doc.is_some())]);
            if let Some(data) = doc {
                digest.update(Sha256::digest(data.as_bytes()));
            }
        }
        Ok(digest.finalize().into())
    }
    pub(super) fn delivery_active(&self) -> bool {
        self.delivery.digest.is_some()
    }
    pub(super) fn verify_delivery(&self, signal: &AtomicUsize) -> Result<(), Error> {
        if let Some(digest) = self.delivery.digest
            && (interrupted_exit(signal).is_some()
                || self.probe_delivery(signal).ok() != Some(digest))
        {
            return Err(changed());
        }
        Ok(())
    }
    pub(super) fn authorize(&self, cmd: &Invocation, signal: &AtomicUsize) -> Result<(), Error> {
        if !self.delivery_active() {
            return Ok(());
        }
        if self.delivery.approved.get().is_some() {
            return Err(changed());
        }
        self.recheck(cmd, signal).ok_or_else(changed)?;
        let values = self
            .environment
            .resolve_references(self.entries(), signal)
            .map_err(|message| Error::Reported("E_ENV_SOURCE_UNAVAILABLE", message))?;
        self.verify_delivery(signal)?;
        self.recheck(cmd, signal).ok_or_else(changed)?;
        let mut answers = Answers::new();
        let mut budget = managed::argument_bytes().ok_or_else(changed)?;
        self.environment
            .compose_delivery(
                &self.globals,
                |scope, key, shared| {
                    if let Some(location) =
                        self.environment.references(scope).and_then(|m| m.get(key))
                    {
                        let name = managed::reference(scope, key, shared);
                        let value = values.get(location)?;
                        if let Some(prior) = answers.get(&name) {
                            if prior != value {
                                return None;
                            }
                        } else {
                            budget = budget.checked_sub(name.len() + value.len() + 10)?;
                            answers.insert(name, value.clone());
                        }
                    }
                    Some(())
                },
                |_, _, _, _| Some(()),
            )
            .ok_or_else(changed)?;
        self.delivery.approved.set(answers).map_err(|_| changed())
    }
    pub(super) fn supplied(&self, scope: &str, key: &str, shared: bool) -> bool {
        self.delivery
            .approved
            .get()
            .and_then(|values| values.get(&managed::reference(scope, key, shared)))
            .is_some_and(|v| !v.is_empty())
    }
    pub(super) fn delivery_values(&self, env: &Values) -> Option<Values> {
        let mut result = env.clone();
        if self.delivery_active() {
            for (key, value) in self.delivery.approved.get()? {
                let slot = result.get_mut(key)?;
                if !slot.is_empty() {
                    return None;
                }
                slot.push_str(value);
            }
            managed::fits(&result)?;
        }
        Some(result)
    }
}
