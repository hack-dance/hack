use super::policy;
use serde_json::Value;
use std::{io, process::Output};

pub(super) struct Outcome {
    pub status: &'static str,
    pub reason: Option<&'static str>,
}

impl Outcome {
    pub const LIVE: Self = Self {
        status: "already_running",
        reason: None,
    };
    pub fn skipped(reason: &'static str) -> Self {
        Self {
            status: "skipped",
            reason: Some(reason),
        }
    }
    pub fn failed(reason: &'static str) -> Self {
        Self {
            status: "failed",
            reason: Some(reason),
        }
    }
    pub fn cancelled(&self) -> bool {
        self.reason.is_some_and(|r| {
            policy::manual(r)
                || matches!(
                    r,
                    "paused" | "global_paused" | "daemon_stopped" | "target_changed"
                )
        })
    }
    pub fn child(result: io::Result<Output>) -> Self {
        let out = match result {
            Ok(out) => out,
            Err(err) => {
                return match err.kind() {
                    io::ErrorKind::TimedOut => Self::failed("start_timeout"),
                    io::ErrorKind::Interrupted => Self::skipped("daemon_stopped"),
                    io::ErrorKind::InvalidData => Self::failed("output_limit"),
                    _ => Self::failed("start_failed"),
                };
            }
        };
        if out.status.success() {
            return Self {
                status: "started",
                reason: None,
            };
        }
        let data: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        let error = &data["error"];
        let reason = error["detail"]["reason"].as_str();
        let allowed: &[&'static str] = match error["code"].as_str() {
            Some("E_CANCELLED") => &["paused", "global_paused", "target_changed"],
            Some("E_CONFIG_INVALID") => &[
                "pending_env_migration",
                "native_unsupported",
                "keychain_unavailable",
            ],
            Some("E_PERMISSION") => &[
                "host_commands_require_manual_start",
                "image_build_requires_manual_start",
                "image_requires_manual_start",
                "command_provider_requires_manual_start",
                "compose_inputs_require_manual_start",
                "env_file_requires_manual_start",
                "pending_env_migration",
                "adopted_project_requires_manual_start",
                "checkout_untrusted",
                "executable_path_untrusted",
                "docker_config_untrusted",
            ],
            Some("E_PROJECT_NOT_FOUND") => return Self::skipped("project_unavailable"),
            Some("E_INTERACTIVE_REQUIRED") => return Self::skipped("interactive_required"),
            Some("E_ENV_KEY_MISSING") => return Self::skipped("env_key_missing"),
            _ => &[],
        };
        if let Some(&r) = allowed.iter().find(|&&r| Some(r) == reason) {
            return Self::skipped(r);
        }
        Self::failed(if out.status.code() == Some(124) {
            "start_timeout"
        } else {
            "start_failed"
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    #[test]
    fn child_text_and_unknown_details_never_enter_progress() {
        let fail = |code: &str, reason: &str| {
            Outcome::child(Ok(Output {
                stdout: serde_json::to_vec(
                    &serde_json::json!({"error":{"code":code,"detail":{"reason":reason}}}),
                )
                .unwrap(),
                stderr: vec![],
                status: std::process::ExitStatus::from_raw(256),
            }))
        };
        assert_eq!(
            fail("E_CONFIG_INVALID", "private").reason,
            Some("start_failed")
        );
        assert_eq!(fail("E_PERMISSION", "paused").reason, Some("start_failed"));
        assert!(fail("E_CANCELLED", "paused").cancelled());
        assert!(fail("E_PERMISSION", "image_requires_manual_start").cancelled());
        assert_eq!(
            fail("E_ENV_KEY_MISSING", "unused").reason,
            Some("env_key_missing")
        );
    }
}
