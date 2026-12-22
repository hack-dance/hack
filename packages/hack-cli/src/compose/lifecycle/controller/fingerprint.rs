//! Hash the same ordered fields as project-lifecycle-controller.ts. Only the
//! digest is persisted. This keeps a rolling upgrade from recycling healthy
//! work or reusing a command whose environment changed.
use super::super::definition::{CommandSpec, Singleton};
use crate::compose::{managed::Values, resource};
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Environment<'a> {
    version: u8,
    effective_env_name: Option<&'a str>,
    entries: Vec<(&'a String, &'a String)>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum Item<'a> {
    UpBefore(Command<'a>),
    Process(Command<'a>),
    Environment { fingerprint: String },
}

#[derive(Serialize)]
struct Command<'a> {
    name: &'a str,
    command: &'a str,
    cwd: Option<&'a str>,
    singleton: Option<&'a Singleton>,
}
impl<'a> From<&'a CommandSpec> for Command<'a> {
    fn from(spec: &'a CommandSpec) -> Self {
        Self {
            name: &spec.service,
            command: &spec.text,
            cwd: spec.cwd.as_deref(),
            singleton: spec.singleton.as_ref(),
        }
    }
}

pub(super) fn hash(
    before: &[CommandSpec],
    processes: &[CommandSpec],
    env: &Values,
    overlay: Option<&str>,
) -> Option<String> {
    let mut entries = env.iter().collect::<Vec<_>>();
    entries.sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
    let hash = resource::digest(&Environment {
        version: 1,
        effective_env_name: overlay,
        entries,
    })?;
    let mut commands = before
        .iter()
        .filter(|s| s.persistent)
        .map(|s| Item::UpBefore(s.into()))
        .chain(processes.iter().map(|s| Item::Process(s.into())))
        .collect::<Vec<_>>();
    commands.push(Item::Environment {
        fingerprint: format!("sha256:{hash}"),
    });
    resource::digest(&commands)
}
