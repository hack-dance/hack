//! Bind a whole-project selection to the command that owns it. Checkout
//! preferences describe a future launch. Shutdown recovers the running
//! binding from matching labels or the last committed launch receipt.
mod model;
mod prerequisites;
use super::{
    CHANGED, Choice, Choices, Error, Observed, checkout, declarations, inspect, observation, parse,
    resolve,
};
use crate::{
    cli::Invocation,
    compose::{launch, managed::Values, status, target::Selection},
    output::stream,
    prompt,
};
pub(in crate::compose) use model::Layout;
use std::{
    io::{self, IsTerminal},
    sync::atomic::AtomicUsize,
};

#[derive(Default)]
pub(in crate::compose) struct Targets {
    choices: Vec<Choice>,
    pending: Option<Option<String>>,
}

impl Targets {
    pub fn prepare(cmd: &Invocation, selection: &Selection) -> Result<Self, Error> {
        let cfg = &selection.compose.settings;
        if cmd.path != "up" || cfg.get("remotes").is_none() {
            return Ok(Self::default());
        }
        let dir = &selection.project.dir;
        let defaults = declarations(dir, cfg)?;
        if defaults.is_empty() {
            return Ok(Self::default());
        }
        let (raw, saved) = checkout::load(dir)?;
        let choices = resolve(cfg, &defaults, &saved, &parse(cmd.value("use"))?)?;
        Ok(Self {
            choices,
            pending: Some(raw),
        })
    }
    pub fn valid(&self, sel: &Selection) -> Option<()> {
        if let Some(pending) = &self.pending {
            let dir = &sel.project.dir;
            if &checkout::load(dir).ok()?.0 != pending {
                return None;
            }
            let order = declarations(dir, &sel.compose.settings).ok()?;
            if !order.keys().eq(self.choices.iter().map(|c| &c.remote)) {
                return None;
            }
        }
        Some(())
    }
    pub fn enabled(&self) -> bool {
        !self.choices.is_empty()
    }
    pub fn confirm(&self, cmd: &Invocation, signal: &AtomicUsize) -> Result<(), Error> {
        for c in &self.choices {
            let key = &c.remote;
            let target = &c.target;
            stream::line(
                io::stderr(),
                &format!(
                    "{key} → {target} · {} · {}{}",
                    c.address(),
                    c.source,
                    c.tunnel()
                ),
                signal,
            )
            .map_err(|_| CHANGED)?;
            if c.spec["confirm"] != true {
                continue;
            }
            if prompt::available(cmd) == Some(true) && io::stderr().is_terminal() {
                let confirmed = prompt::ask(signal, |p| {
                    p.confirm(
                        &format!("{key} → {target}  this target asks first. continue?"),
                        false,
                    )
                });
                if !matches!(confirmed, Ok(true)) {
                    return Err(Error::Closed("E_CANCELLED", "Remote selection cancelled."));
                }
            } else if c.source != "--use" {
                return Err(Error::Reported(
                    "E_INTERACTIVE_REQUIRED",
                    format!("Name {key}={target} with --use on this command."),
                ));
            }
        }
        Ok(())
    }
    pub fn receipt(&self) -> Choices {
        self.choices
            .iter()
            .map(|c| (c.remote.clone(), format!("{}:{}", c.identity(), c.source)))
            .collect()
    }

    pub fn shutdown(
        sel: &Selection,
        project: &str,
        output: &str,
        signal: &AtomicUsize,
    ) -> Result<Self, Error> {
        let dir = &sel.project.dir;
        let cfg = &sel.compose.settings;
        let branch = sel.instance.branch.as_ref().map(|_| project);
        let observed = Observed::prepare(dir, cfg, branch).ok_or(CHANGED)?;
        let saved = launch::document(dir)
            .ok_or(CHANGED)?
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|doc| {
                let record = doc["entries"]
                    .as_array()?
                    .iter()
                    .find(|entry| entry["composeProject"] == project)?;
                serde_json::from_value::<Choices>(record["remoteTargets"].clone()).ok()
            })
            .unwrap_or_default();
        let rows = status::parse(output).ok_or(CHANGED)?;
        let mut choices = Vec::new();
        for report in observed.read(&rows, &saved) {
            if let Some(c) = report.choice {
                choices.push(c)
            } else {
                stream::line(
                    io::stderr(),
                    &format!(
                        "! {} · running target unavailable · bindings omitted",
                        report.service
                    ),
                    signal,
                )
                .map_err(|_| CHANGED)?;
            }
        }
        Ok(Self {
            choices,
            pending: None,
        })
    }

    pub fn hooks(&self, values: &Values, signal: &AtomicUsize) -> Result<Values, Error> {
        self.bindings(values, Some(signal), false)
    }

    fn bindings(
        &self,
        values: &Values,
        host: Option<&AtomicUsize>,
        optional: bool,
    ) -> Result<Values, Error> {
        let mut mapped = Values::new();
        let mut room = crate::compose::managed::argument_bytes().ok_or(CHANGED)?;
        const TOO_LARGE: Error = Error::Closed(
            "E_CONFIG_INVALID",
            "Remote bindings exceed the process environment limit.",
        );
        for c in &self.choices {
            let local = c.spec["service"].as_str();
            let mut value = if let Some(s) = local.or_else(|| c.spec["hostname"].as_str()) {
                s
            } else {
                let key = c.spec["hostname"]["env_ref"].as_str().ok_or(CHANGED)?;
                match values.get(key).filter(|s| !s.is_empty()) {
                    Some(v) => v.as_str(),
                    None if optional => continue,
                    None if host.is_some() => {
                        stream::line(io::stderr(),&format!("! {} · {key} unavailable · bindings omitted · restore the managed variable",c.remote),host.ok_or(CHANGED)?).map_err(|_|CHANGED)?;
                        continue;
                    }
                    None => {
                        return Err(Error::Reported(
                            "E_CONFIG_INVALID",
                            format!("Missing managed environment value for {key}."),
                        ));
                    }
                }
            };
            if host.is_some()
                && (local.is_some() || matches!(value, "host.docker.internal" | "host-gateway"))
            {
                value = "127.0.0.1";
            }
            let port = c.port().to_string();
            for (k, t) in c.declaration["env"].as_object().into_iter().flatten() {
                let template = t.as_str().ok_or(CHANGED)?;
                // Expand the template once. Braces inside a supplied value are data.
                let hosts = template.matches("{host}").count();
                let ports = template.matches("{port}").count();
                let literal = template.len() - 6 * (hosts + ports);
                room = room
                    .checked_sub(literal)
                    .and_then(|n| n.checked_sub(value.len().checked_mul(hosts)?))
                    .and_then(|n| n.checked_sub(port.len().checked_mul(ports)?))
                    .ok_or(TOO_LARGE)?;
                let mut parts = template.split("{host}");
                let mut out = parts.next().unwrap_or_default().replace("{port}", &port);
                for part in parts {
                    out.push_str(value);
                    out.push_str(&part.replace("{port}", &port));
                }
                mapped.insert(k.clone(), out);
            }
        }
        Ok(mapped)
    }
}
