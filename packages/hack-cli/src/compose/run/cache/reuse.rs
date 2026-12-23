//! A running replica may still mount yesterday's fingerprint. Ask for
//! immutable IDs and volume names only. An inconclusive probe means that
//! Compose must reconcile dependencies.
use super::{Cache, Selection, Value};
use crate::{compose::docker, host::Program};
use std::{
    sync::atomic::AtomicUsize,
    time::{Duration, Instant},
};

const FORMAT: &str = r#"{"id":{{json .Id}},"running":{{json .State.Running}},"project":{{json (index .Config.Labels "com.docker.compose.project")}},"service":{{json (index .Config.Labels "com.docker.compose.service")}},"mounts":{{json .Mounts}}}"#;

fn id(text: &str) -> bool {
    (12..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

impl Cache {
    pub(in crate::compose::run) fn allow_probe(&self) -> bool {
        !self.disabled
    }
    pub(in crate::compose::run) fn reuse(
        &self,
        sel: &Selection,
        service: &str,
        row: &Value,
        signal: &AtomicUsize,
    ) -> Option<()> {
        if self.volumes.is_empty() {
            return Some(());
        }
        let prefix = row["ID"].as_str().filter(|s| id(s))?;
        let mut command = sel.client(signal).transport()?;
        command.args(["inspect", "--format", FORMAT, prefix]);
        let result = docker::read(
            &mut Program::prepare(&command)?.into_command(),
            signal,
            Instant::now() + Duration::from_secs(15),
        )
        .ok()?;
        if result.code != 0 {
            return None;
        }
        let info: Value = serde_json::from_str(&result.stdout).ok()?;
        let full = info["id"].as_str()?;
        if full.len() != 64
            || !id(full)
            || !full.starts_with(prefix)
            || info["running"] != true
            || info["project"] != sel.log_project()?
            || info["service"] != service
        {
            return None;
        }
        let mounts = info["mounts"].as_array()?;
        self.volumes
            .iter()
            .all(|v| {
                mounts
                    .iter()
                    .any(|m| m["Type"] == "volume" && m["Name"] == v.as_str())
            })
            .then_some(())
    }
}
