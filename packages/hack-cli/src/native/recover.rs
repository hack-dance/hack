//! Recover once through the provider's ownership checks. A status failure
//! (including a missing temporary home) must never prevent recovery itself.
use super::*;
use crate::launcher;
use hack_runtime_core::{Candidate, provider};

fn summary(before: Option<&str>, phase: &str, launcher: &str) -> String {
    if phase == "uninitialized" {
        return "Native runtime has nothing to recover in this home.".to_owned();
    }
    if before == Some(phase)
        && matches!(
            phase,
            "stopped"
                | "stopped-before-engine"
                | "stopped-after-engine-failure"
                | "recovered-unclean"
        )
    {
        return format!(
            "Native runtime has nothing to recover; its state is {phase}. Run {launcher} up to start."
        );
    }
    format!("Native runtime recovered; its state is now {phase}. Run {launcher} up to start again.")
}

pub(super) fn run(
    cmd: &Invocation,
    exe: &Path,
    home: &Path,
    binary: PathBuf,
) -> Option<io::Result<ExitCode>> {
    if !cmd.only(&["json", "no-interactive"])
        || !cfg!(all(target_os = "macos", target_arch = "aarch64"))
    {
        return None;
    }
    let launcher = launcher::display_name(exe)?;
    let json = cmd.flag("json");
    let mut candidate = match Candidate::discover_installed(home) {
        Ok(candidate) => candidate,
        Err(error) => return Some(output::closed(json, &failed(error))),
    };
    candidate.executable = binary;
    let before = if json {
        None
    } else {
        provider::status(&candidate).ok().map(|s| s.phase)
    };
    Some(match provider::recover(&candidate) {
        Ok(status) => if json {
            serde_json::to_string(&status)
                .map_err(io::Error::from)
                .and_then(|line| output::text(&line))
        } else {
            output::text(&summary(before.as_deref(), &status.phase, &launcher))
        }
        .map(|()| ExitCode::SUCCESS),
        Err(error) => {
            let message = if error.message_fixed {
                &error.message
            } else {
                "Native runtime recovery did not complete. Check the selected home and its current owner. No request was replayed."
            };
            output::with_detail(
                json,
                "E_LIFECYCLE_FAILED",
                message,
                serde_json::json!({ "nativeCode": error.code }),
            )
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_only_claims_no_change_for_a_known_stopped_state() {
        assert_eq!(
            summary(None, "uninitialized", "hack"),
            "Native runtime has nothing to recover in this home."
        );
        for phase in [
            "stopped",
            "stopped-before-engine",
            "stopped-after-engine-failure",
            "recovered-unclean",
        ] {
            let unchanged = summary(Some(phase), phase, "hack-next");
            assert!(unchanged.contains("nothing to recover"));
            assert!(unchanged.contains("hack-next up"));
            assert!(summary(None, phase, "hack").contains("start again"));
        }
    }
}
