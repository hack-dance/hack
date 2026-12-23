//! Query all profiles with the running instance's managed overlay. Only
//! transport selectors may alter how the caller's Compose client runs.
use super::{CHANGED, Context, Error};
use crate::{
    compose::{
        client::Client,
        launch,
        status::{self, Row, field},
    },
    config::{self, ExecutionEnv},
    project::Project,
    settings,
};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

fn allowed(key: &str) -> bool {
    if matches!(
        key,
        "DOCKER_HOST"
            | "DOCKER_CONTEXT"
            | "DOCKER_TLS_VERIFY"
            | "DOCKER_CERT_PATH"
            | "COMPOSE_PROJECT_NAME"
            | "COMPOSE_PROFILES"
    ) {
        return true;
    }
    ordinary(key)
}
pub(super) use crate::inputs::ordinary_env as ordinary;

pub(super) struct Active {
    rows: Vec<Row>,
    record: Value,
    raw: Option<String>,
    env: ExecutionEnv,
    globals: BTreeMap<String, String>,
}

pub(super) fn observed<'a>(
    rows: impl IntoIterator<Item = &'a Row>,
    remote: &str,
) -> Result<Option<&'a str>, ()> {
    let prefix = format!("dev.hack.remote.{remote}=");
    let (mut running, mut idle) = (HashSet::new(), HashSet::new());
    let mut active = false;
    for row in rows {
        let Some(labels) = field(row, "Labels") else {
            continue;
        };
        if labels
            .split(',')
            .any(|s| s.eq_ignore_ascii_case("com.docker.compose.oneoff=true"))
        {
            continue;
        }
        let stopped = matches!(field(row, "State"), Some("exited" | "dead" | "created"));
        active |= !stopped;
        if let Some(id) = labels.split(',').find_map(|l| l.strip_prefix(&prefix)) {
            if stopped {
                idle.insert(id);
            } else {
                running.insert(id);
            }
        }
    }
    let observed = if active { running } else { idle };
    if observed.len() > 1 {
        return if active { Err(()) } else { Ok(None) };
    }
    Ok(observed.into_iter().next())
}

impl Active {
    pub(super) fn check(&self, ctx: &Context<'_>) -> Option<()> {
        (launch::document(&ctx.project.dir)? == self.raw
            && self.env.compose_globals(ctx.signal)? == self.globals)
            .then_some(())
    }
    pub(super) fn stopped(&self) -> bool {
        self.rows.is_empty()
    }
    pub(super) fn describe(&self, key: &str) -> String {
        let Ok(Some(id)) = observed(&self.rows, key) else {
            return if self.stopped() { "stopped" } else { "unknown" }.into();
        };
        let Some((target, digest)) = id.split_once(':') else {
            return "unknown".into();
        };
        if !super::name(target) || !super::name(digest) {
            return "unknown".into();
        }
        let source = self.record["remoteTargets"][key]
            .as_str()
            .and_then(|s| s.rsplit_once(':'))
            .filter(|(saved, source)| {
                *saved == id && matches!(*source, "checkout" | "default" | "--use")
            })
            .map_or("source unknown", |(_, source)| source);
        format!("{target} ({source})")
    }
}

pub(super) fn read(ctx: &Context<'_>) -> Result<Active, Error> {
    let dir = &ctx.project.dir;
    let name = ctx.instance.name(&ctx.compose.name);
    let raw = launch::document(dir).ok_or(CHANGED)?;
    let record = match raw.as_deref() {
        Some(s) => {
            let doc: Value = serde_json::from_str(s).map_err(|_| CHANGED)?;
            doc["entries"]
                .as_array()
                .ok_or(CHANGED)?
                .iter()
                .find(|r| r["composeProject"] == name)
                .cloned()
                .unwrap_or(Value::Null)
        }
        None => Value::Null,
    };
    let overlay = match record.get("envName") {
        Some(Value::Null) => Some(None),
        Some(v) => Some(config::overlay(v.as_str().ok_or(CHANGED)?).ok_or(CHANGED)?),
        None => None,
    };
    let project = Project::exact(&ctx.project.root, dir).ok_or(CHANGED)?;
    let env = ExecutionEnv::for_compose(
        ctx.cmd,
        project,
        settings::home().ok_or(CHANGED)?,
        overlay,
        ctx.signal,
    )
    .ok_or(CHANGED)?;
    let globals = env.compose_globals(ctx.signal).ok_or(CHANGED)?;
    if ["DOCKER_CONFIG", "HOME", "PATH", "COMPOSE_ENV_FILES"]
        .iter()
        .any(|key| {
            globals
                .get(*key)
                .is_some_and(|s| std::env::var(key).as_ref().ok() != Some(s))
        })
    {
        return Err(Error::Usage(
            "Run hack use with the same Compose client settings in the caller environment.".into(),
        ));
    }
    let mut managed = globals.clone();
    managed.retain(|key, _| allowed(key));
    let client = Client {
        cwd: dir,
        globals: &managed,
        signal: ctx.signal,
    };
    let mut command = client.compose(ctx.instance.branch.as_ref().map(|_| name.as_str()));
    command.args(["--profile", "*", "ps", "--all", "--format", "json"]);
    let mut active = Active {
        rows: Vec::new(),
        record,
        raw,
        env,
        globals,
    };
    ctx.recheck()
        .and_then(|_| active.check(ctx))
        .ok_or(CHANGED)?;
    active.rows = status::inspect_rows(&mut command, ctx.signal, &managed)
        .map_err(|(code, msg)| Error::Reported(code, msg))?;
    active
        .rows
        .retain(|row| !matches!(field(row, "State"), Some("exited" | "dead")));
    ctx.recheck()
        .and_then(|_| active.check(ctx))
        .ok_or(CHANGED)?;
    Ok(active)
}
