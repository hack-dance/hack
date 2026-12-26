use super::{CHANGED, Error, Invocation, Selection, Targets, Values, inspect, observation};
use crate::{
    compose::{docker, managed, run::Generated, service_name},
    host::Program,
};
use hack_runtime_core::Hex;
use indexmap::IndexSet;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const INVALID: Error = Error::Closed(
    "E_CONFIG_INVALID",
    "Could not resolve Compose services and dependencies for remote selection.",
);

pub(in crate::compose) struct Layout {
    pub file: Generated,
    pub targets: Vec<String>,
    pub inactive: Vec<String>,
}

fn excluded<'a>(model: &'a Value, service: &'a str, inactive: &[String]) -> Option<&'a str> {
    let mut seen = HashSet::new();
    let mut work = vec![service];
    while let Some(name) = work.pop() {
        if !seen.insert(name) {
            continue;
        }
        if inactive.iter().any(|s| s == name) {
            return Some(name);
        }
        let spec = &model[name];
        for key in ["network_mode", "ipc", "pid"] {
            if let Some(s) = spec[key].as_str().and_then(|v| v.strip_prefix("service:")) {
                work.push(s)
            }
        }
        for key in ["links", "volumes_from"] {
            for item in spec[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !item.starts_with("container:") {
                    work.push(item.split(':').next().unwrap_or_default());
                }
            }
        }
        if let Some(deps) = spec["depends_on"].as_object() {
            work.extend(deps.keys().map(String::as_str))
        }
    }
    None
}

impl Targets {
    fn services(&self, model: &Value, active: &str) -> Result<(Vec<String>, Vec<String>), Error> {
        let mut selected = IndexSet::new();
        let mut backing = indexmap::IndexMap::new();
        for c in &self.choices {
            if let Some(service) = c.spec["service"].as_str() {
                selected.insert(service.to_owned());
            }
            for (target, spec) in c.declaration["targets"].as_object().ok_or(INVALID)? {
                if let Some(s) = spec["service"].as_str() {
                    backing
                        .entry(s.to_owned())
                        .or_insert_with(|| format!("{}={target}", c.remote));
                }
            }
        }
        let inactive = backing
            .keys()
            .filter(|s| !selected.contains(*s))
            .cloned()
            .collect::<Vec<_>>();
        let mut names = active
            .lines()
            .map(str::trim)
            .filter(|name| !name.is_empty() && !inactive.iter().any(|s| s == name))
            .map(str::to_owned)
            .collect::<IndexSet<_>>();
        names.extend(selected);
        if names.is_empty() {
            return Err(Error::Closed(
                "E_USAGE",
                "No Compose service is available with this remote selection.",
            ));
        }
        for name in names.iter().chain(&inactive) {
            if !service_name(name) || !model[name].is_object() {
                return Err(Error::Closed(
                    "E_CONFIG_INVALID",
                    "Could not resolve active Compose services for remote selection.",
                ));
            }
        }
        for name in &names {
            if let Some(dep) = excluded(model, name, &inactive) {
                let arg = &backing[dep];
                return Err(Error::Reported(
                    "E_CONFIG_INVALID",
                    format!(
                        "Compose service {name} requires excluded backing service {dep}. Run hack up --use {arg}."
                    ),
                ));
            }
        }
        Ok((names.into_iter().collect(), inactive))
    }

    pub fn layout(
        &self,
        sel: &Selection,
        cmd: &Invocation,
        signal: &AtomicUsize,
        env: &mut Values,
        check: impl Fn() -> Option<()>,
    ) -> Result<Layout, Error> {
        let project = sel
            .instance
            .branch
            .as_ref()
            .map(|_| sel.instance.name(&sel.compose.name));
        let mut compose = sel.client(signal).compose(project.as_deref());
        compose.args([
            "--profile",
            "*",
            "config",
            "--no-env-resolution",
            "--format",
            "json",
        ]);
        let read = |cmd: &std::process::Command| {
            check().ok_or(CHANGED)?;
            let mut command = Program::prepare(cmd).ok_or(INVALID)?.into_command();
            let reply = docker::read(
                &mut command,
                signal,
                Instant::now() + Duration::from_secs(15),
            )
            .map_err(|_| INVALID)?;
            check().ok_or(CHANGED)?;
            Ok::<_, Error>(reply)
        };
        // Down must remain possible with no remote bindings. Ask Compose to
        // load every profile this way before stopping or creating anything.
        let reply = read(&compose)?;
        if reply.code != 0 {
            if let Some((_, rest)) = reply.stderr.split_once("required variable ")
                && let Some((key, _)) = rest.split_once(" is missing a value")
                && self
                    .choices
                    .iter()
                    .any(|c| c.declaration["env"].get(key).is_some())
            {
                return Err(Error::Reported(
                    "E_CONFIG_INVALID",
                    format!(
                        "Compose requires remote binding {key}. Give it a default (${{{key}:-}}) because the binding is unavailable at hack down."
                    ),
                ));
            }
            return Err(Error::Closed(
                "E_CONFIG_INVALID",
                "Compose could not resolve services without remote bindings. Check that the Compose file can load without them.",
            ));
        }
        let doc: Value = serde_json::from_str(&reply.stdout).map_err(|_| INVALID)?;
        let model = &doc["services"];
        let services = model.as_object().ok_or(INVALID)?;
        if services
            .keys()
            .any(|s| !service_name(s) || !sel.compose.services.contains(s))
            || services.len() != sel.compose.services.len()
        {
            return Err(INVALID);
        }
        for (key, value) in self.bindings(&sel.globals, None, true)? {
            if inspect::ordinary(&key) {
                env.insert(key, value);
            }
        }
        let mut active = sel.compose_command(cmd, signal, project.as_deref(), &[]);
        active.envs(&*env).args(["config", "--services"]);
        let active = read(&active)?;
        if active.code != 0 {
            return Err(INVALID);
        }
        let (targets, inactive) = self.services(model, &active.stdout)?;
        let dir = &sel.project.dir;
        let owner = observation::owner(dir, project.as_deref()).ok_or(CHANGED)?;
        let mut labels = json!({"dev.hack.remote-instance":owner});
        for c in &self.choices {
            labels[format!("dev.hack.remote.{}", c.remote)] = Value::String(c.identity());
        }
        let mut output = json!({"services":{}});
        for service in services.keys() {
            let mut effective = sel.globals.clone();
            effective.extend(
                managed::Bindings::resolve(sel, Some(service), |_, _, _| Some(()))
                    .ok_or(CHANGED)?
                    .current
                    .ok_or(CHANGED)?,
            );
            let mut spec = json!({"labels":labels});
            for (key, value) in self.bindings(&effective, None, false)? {
                // Prefer a distinct reference namespace. A binding may intentionally
                // override a service variable without changing any other service.
                let reference = format!("HACK_REMOTE_{}", managed::reference(service, &key, false));
                if env.insert(reference.clone(), value).is_some() {
                    return Err(INVALID);
                }
                spec["environment"][&key] = Value::String(format!("${{{reference}}}"));
            }
            output["services"][service] = spec;
            managed::fits(env).ok_or(INVALID)?;
        }
        let text = serde_json::to_string(&output).map_err(|_| INVALID)? + "\n";
        let revision = Hex(Sha256::digest(text.as_bytes()));
        let file = Generated::prepare(
            dir,
            c".internal",
            &format!("compose.remote.override.{owner}.{revision:x}.yml"),
            text,
        )
        .ok_or(CHANGED)?;
        check().ok_or(CHANGED)?;
        Ok(Layout {
            file,
            targets,
            inactive,
        })
    }
}
