//! Use the installed CLI's renderer to bring an existing login daemon
//! up to date. A failed reconcile is a warning after a committed update.
use super::{install::Installed, visible};
use crate::{
    daemon,
    process::{self, Task},
    projects::autostart::TrustedTree,
};
use serde::Serialize;
use serde_json::Value;
use std::{path::Path, sync::atomic::AtomicUsize, time::Duration};

#[derive(Serialize, Debug)]
#[serde(tag = "status", rename_all = "lowercase")]
pub(super) enum Outcome {
    Skipped {
        reason: &'static str,
    },
    Reconciled {
        manager: &'static str,
        action: &'static str,
        stale_reasons: Vec<&'static str>,
    },
    Failed {
        message: String,
        next_step: &'static str,
    },
}

impl Outcome {
    pub fn human(&self) -> Option<String> {
        match self {
            Self::Failed { message, next_step } => Some(format!(
                "hackd was not updated: {} | Run: {next_step}",
                visible(Path::new(message))
            )),
            Self::Reconciled {
                manager, action, ..
            } if *action != "none" => {
                Some(format!("hackd {action} ({manager}) on the new version."))
            }
            _ => None,
        }
    }
    fn failed(message: impl Into<String>) -> Self {
        Self::Failed {
            message: message.into(),
            next_step: "hack daemon install",
        }
    }
}

fn parse(code: i32, bytes: &[u8]) -> Outcome {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return Outcome::failed(format!(
            "hack daemon start exited {code} without a JSON result"
        ));
    };
    let data = &value["data"];
    if !value.is_object()
        || (value["ok"] == true
            && data.is_object()
            && (code != 0 || data["schema"] != "hack.daemon-start.v1"))
    {
        return Outcome::failed("hack daemon start printed an unexpected result");
    }
    if value["ok"] != true || !data.is_object() {
        return Outcome::failed(
            value["error"]["message"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("hack daemon start exited {code}")),
        );
    }
    let pick = |key: &str, allowed: &[&'static str]| {
        allowed
            .iter()
            .copied()
            .find(|s| data[key] == *s)
            .unwrap_or("none")
    };
    Outcome::Reconciled {
        manager: pick("manager", &["launchd", "systemd"]),
        action: pick(
            "action",
            &[
                "started",
                "restarted",
                "reinstalled",
                "installed",
                "stopped",
            ],
        ),
        stale_reasons: data["stale_reasons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                ["content", "program-missing", "version-mismatch"]
                    .into_iter()
                    .find(|s| v == *s)
            })
            .collect(),
    }
}

pub(super) fn reconcile(exe: &Path, installed: &Installed, signal: &AtomicUsize) -> Outcome {
    match daemon::post_update_running(signal) {
        None => {
            return Outcome::Skipped {
                reason: "no-service",
            };
        }
        Some(false) => {
            return Outcome::Skipped {
                reason: "not-running",
            };
        }
        Some(true) => (),
    }
    let mut tree = TrustedTree::new(signal, cfg!(target_os = "macos"));
    let Some(path) = exe.to_str().filter(|_| {
        tree.executable(exe).and_then(|_| tree.finish()).is_some()
            && installed.binary.verify(exe, signal).is_ok()
    }) else {
        return Outcome::Failed {
            message: format!(
                "the new hack was not run to update hackd: {} could not be verified after installation",
                visible(exe)
            ),
            next_step: "hack daemon start",
        };
    };
    let result = Task::capture_bounded(
        process::tool(path)
            .args(["daemon", "start", "--json"])
            .env("HACK_NO_INTERACTIVE", "1")
            .env("HACK_DAEMON_RECONCILE_ONLY", "1"),
        &[],
        signal,
        Duration::from_secs(60),
        65536,
        65536,
    );
    match result {
        Ok(output) => parse(output.status.code().unwrap_or(1), &output.stdout),
        Err(e) => Outcome::failed(format!("hack daemon start failed ({e})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks_start_status_schema_and_sanitizes_child_output() {
        let good=br#"{"ok":true,"data":{"schema":"hack.daemon-start.v1","manager":"systemd","action":"restarted","stale_reasons":["content","other","version-mismatch"]}}"#;
        let result = parse(0, good);
        assert_eq!(
            result.human().unwrap(),
            "hackd restarted (systemd) on the new version."
        );
        assert_eq!(
            serde_json::to_value(result).unwrap()["stale_reasons"],
            serde_json::json!(["content", "version-mismatch"])
        );
        for (rc, msg) in [
            (1, good.as_slice()),
            (0, b"{}"),
            (0, b"not json"),
            (0, br#"{"ok":true,"data":{}}"#),
        ] {
            assert!(matches!(parse(rc, msg), Outcome::Failed { .. }))
        }
        let err = parse(1, br#"{"ok":false,"error":{"message":"\u001b[1m"}}"#);
        assert!(!err.human().unwrap().contains('\x1b'));
    }
}
