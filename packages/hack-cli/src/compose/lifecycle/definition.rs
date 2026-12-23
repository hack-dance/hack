//! A project's declarations are shared by the listing and the runner.
//! Rendering a persistent command never authorizes a finite hook to run it.
use crate::{output::display, settings};
use serde::Serialize;
use serde_json::Value;
use std::io::{self, Write};

#[derive(Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) struct Singleton {
    pub ports: Vec<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_conflict: Option<String>,
}
impl Singleton {
    fn parse(value: &Value) -> Option<Self> {
        let mut unique = std::collections::HashSet::new();
        let ports = value["ports"]
            .as_array()?
            .iter()
            .filter_map(|v| {
                let n = v.as_f64()?;
                (n > 0. && n.fract() == 0. && unique.insert(n as u64)).then_some(n as u64)
            })
            .collect::<Vec<_>>();
        let on_conflict = value["onConflict"]
            .as_str()
            .map(settings::trim)
            .filter(|v| matches!(*v, "adopt" | "fail"))
            .map(str::to_owned);
        (!ports.is_empty()).then_some(Self { ports, on_conflict })
    }
}

#[derive(Serialize, PartialEq)]
pub(super) struct CommandSpec {
    pub name: Option<String>,
    #[serde(rename = "command")]
    pub text: String,
    pub cwd: Option<String>,
    pub(super) service: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(super) persistent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) singleton: Option<Singleton>,
}

#[derive(Default, Serialize, PartialEq)]
pub(crate) struct Definition {
    pub(super) up_before: Vec<CommandSpec>,
    pub(super) up_after: Vec<CommandSpec>,
    pub(super) down_before: Vec<CommandSpec>,
    pub(super) down_after: Vec<CommandSpec>,
    pub(super) processes: Vec<CommandSpec>,
}

fn parse(item: &Value, startup: bool, index: usize) -> Option<CommandSpec> {
    let field = |key: &str| item.get(key).and_then(Value::as_str).map(settings::trim);
    let text = item
        .as_str()
        .map(settings::trim)
        .or_else(|| startup.then(|| field("run")).flatten())
        .or_else(|| field("command"))
        .filter(|s| !s.is_empty())?;
    let name = field("name").filter(|s| !s.is_empty()).map(String::from);
    Some(CommandSpec {
        service: name.clone().unwrap_or_else(|| format!("hook-{index}")),
        text: text.to_owned(),
        name,
        cwd: field("cwd").filter(|s| !s.is_empty()).map(String::from),
        persistent: item["persistent"] == true,
        singleton: Singleton::parse(&item["singleton"]),
    })
}
fn commands(value: Option<&Value>) -> Vec<CommandSpec> {
    let mut steps = Vec::new();
    for v in value.and_then(Value::as_array).into_iter().flatten() {
        if let Some(cmd) = parse(v, false, steps.len() + 1) {
            steps.push(cmd);
        }
    }
    steps
}
impl Definition {
    pub fn read(config: &Value) -> Self {
        let lifecycle = &config["lifecycle"];
        let mut out = Self {
            up_before: commands(lifecycle.pointer("/up/before")),
            up_after: commands(lifecycle.pointer("/up/after")),
            down_before: commands(lifecycle.pointer("/down/before")),
            down_after: commands(lifecycle.pointer("/down/after")),
            processes: commands(lifecycle.get("processes"))
                .into_iter()
                .filter(|p| p.name.is_some())
                .map(|mut p| {
                    p.persistent = false;
                    p
                })
                .collect(),
        };
        let mut index = 0;
        for item in config["startup"].as_array().into_iter().flatten() {
            let Some(mut cmd) = parse(item, true, out.up_before.len() + 1) else {
                continue;
            };
            if cmd.persistent {
                index += 1;
                cmd.service = cmd
                    .name
                    .get_or_insert_with(|| format!("startup-{index}"))
                    .clone();
                cmd.persistent = false;
                out.processes.push(cmd);
            } else {
                out.up_before.push(cmd);
            }
        }
        out
    }
    fn steps(&self) -> impl Iterator<Item = (&'static str, &CommandSpec)> {
        [
            ("up.before", &self.up_before),
            ("up.after", &self.up_after),
            ("down.before", &self.down_before),
            ("down.after", &self.down_after),
        ]
        .into_iter()
        .flat_map(|(phase, steps)| steps.iter().map(move |cmd| (phase, cmd)))
    }
    pub fn empty(&self) -> bool {
        self.processes.is_empty() && self.steps().next().is_none()
    }
    pub(super) fn supported(&self) -> bool {
        let mut names = std::collections::HashSet::new();
        self.steps().all(|(phase, cmd)| {
            !cmd.text.contains('\0')
                && (!cmd.persistent || (phase == "up.before" && names.insert(&cmd.service)))
        }) && self
            .processes
            .iter()
            .all(|cmd| !cmd.text.contains('\0') && names.insert(&cmd.service))
    }
    pub fn render(&self, out: &mut dyn Write, color: bool) -> io::Result<()> {
        writeln!(out, "\nStartup & lifecycle")?;
        display::write_kv(
            &mut *out,
            "",
            &[
                (
                    "Startup hooks",
                    &(self.up_before.len() + self.up_after.len()).to_string(),
                ),
                (
                    "Shutdown hooks",
                    &(self.down_before.len() + self.down_after.len()).to_string(),
                ),
                (
                    "Persistent hooks",
                    &self
                        .steps()
                        .filter(|(_, cmd)| cmd.persistent)
                        .count()
                        .to_string(),
                ),
                ("Persistent processes", &self.processes.len().to_string()),
            ],
        )?;
        let rows = self
            .steps()
            .map(|(phase, cmd)| {
                [
                    phase,
                    if cmd.persistent { "yes" } else { "" },
                    &cmd.service,
                    cmd.name.as_deref().unwrap_or(""),
                    cmd.cwd.as_deref().unwrap_or(""),
                    &cmd.text,
                ]
            })
            .collect::<Vec<_>>();
        if !rows.is_empty() {
            display::write_table(
                &mut *out,
                ["Phase", "Persistent", "Service", "Name", "Cwd", "Command"],
                &rows,
                color,
            )?;
        }
        if !self.processes.is_empty() {
            let rows = self
                .processes
                .iter()
                .map(|p| {
                    [
                        p.service.as_str(),
                        p.service.as_str(),
                        p.cwd.as_deref().unwrap_or(""),
                        p.text.as_str(),
                    ]
                })
                .collect::<Vec<_>>();
            display::write_table(out, ["Process", "Service", "Cwd", "Command"], &rows, color)?;
        }
        Ok(())
    }
}
