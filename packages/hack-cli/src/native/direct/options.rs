//! Option errors shared by Native image projects. Resolve the project format
//! and engine before reporting them. Authored commands have different rules.
use super::{ExitCode, Invocation, io, output};
use crate::authored;

pub(super) enum Refusal {
    Usage(String),
    Coded(&'static str),
    TargetedStart,
    SnapshotBounds,
    SnapshotService,
    InvalidArguments,
    RemoveData,
}

impl Refusal {
    pub(super) fn select(cmd: &Invocation) -> Option<Self> {
        let path = cmd.path.as_str();
        let has = |name| cmd.value(name).is_some_and(|v| !v.is_empty());
        let usage = |message: &str| Some(Self::Usage(message.to_owned()));
        match path {
            "logs" => {
                return authored::log_usage(cmd).map(Self::Usage).or_else(|| {
                    if cmd.follows_logs() {
                        let service = cmd.value("@service")?;
                        if !crate::native::service_name(service) {
                            return usage("Native --follow requires one service name.");
                        }
                        if cmd.native_tail(true).is_none() {
                            return usage("Native --tail requires an integer from 0 to 1000.");
                        }
                        return None;
                    }
                    if cmd.native_tail(false).is_none() {
                        return Some(Self::SnapshotBounds);
                    }
                    cmd.value("@service")
                        .is_some_and(|s| !crate::native::service_name(s))
                        .then_some(Self::SnapshotService)
                });
            }
            "exec" | "run"
                if super::exec::selection_refusal(cmd).is_none()
                    && super::exec::command_options(cmd)
                    && crate::native::Arguments::with_service_default(cmd).is_none() =>
            {
                return Some(Self::InvalidArguments);
            }
            "ps" if has("profile") => {
                return usage("Native ps does not support profile filtering.");
            }
            "up" | "down" | "restart" => {}
            _ => return None,
        }
        if let Some(message) = crate::project::lifecycle_options(cmd, true) {
            return usage(message);
        }
        if path == "down" {
            if cmd.value("service").is_some() {
                return usage("down --service only stops a service on the local Compose backend.");
            }
            let remove = cmd.flag("remove-data");
            if remove && cmd.flag("recover") {
                return usage(
                    "Native down --recover retains data; it cannot be combined with --remove-data.",
                );
            }
            if has("env")
                || has("profile")
                || has("target")
                || cmd.value("timeout").is_some()
                || cmd.flag("prune-caches")
                || (!remove && cmd.flag("yes"))
            {
                return usage(authored::down_options(remove));
            }
            return remove.then_some(Self::RemoveData);
        }
        if path == "up" && cmd.value("use").is_some() {
            return usage("--use requires the Compose backend.");
        }
        if cmd.flag("recover-frontend") {
            return None;
        }
        if has("target") {
            return Some(Self::Coded(if path == "restart" {
                "Native `hack restart` does not support --target; it starts the selected project on this host. Run it without --target."
            } else {
                "Native `hack up` does not support --target; it starts the selected project on this host. Run it without --target."
            }));
        }
        if path == "up" && cmd.values("@services").next().is_some() {
            return Some(Self::TargetedStart);
        }
        if path == "restart" && cmd.values("@services").next().is_some() {
            return Some(Self::Coded(
                "Native `hack restart` starts the whole project; service selection is not supported. Run it without service names.",
            ));
        }
        None
    }

    pub(super) fn needs_direct_run(&self) -> bool {
        matches!(
            self,
            Self::TargetedStart | Self::SnapshotBounds | Self::SnapshotService | Self::RemoveData
        )
    }

    pub(super) fn show(&self, cmd: &Invocation, authored: bool) -> io::Result<ExitCode> {
        let json = cmd.flag("json");
        match self {
            Self::Usage(message) if json && cmd.follows_logs() => {
                output::stream_error("E_USAGE", message)
            }
            Self::Usage(message) => output::usage(json, &cmd.path, message),
            Self::Coded(message) => output::failure(json, "E_USAGE", message),
            Self::SnapshotBounds | Self::SnapshotService if authored => output::failure(
                json,
                "E_NATIVE_PROJECT_UNSUPPORTED",
                "hack logs: the service name is not valid, or --tail is outside 1 to 1000 (0 to 1000 with --follow). This request ran no input or runtime operation.",
            ),
            Self::InvalidArguments if authored => output::failure(
                json,
                "E_NATIVE_PROJECT_UNSUPPORTED",
                &format!(
                    "hack {0}: it needs one service and a command, as in hack {0} <service> -- <command>, and --workdir must be an absolute path. This request ran no input or runtime operation.",
                    cmd.path
                ),
            ),
            Self::InvalidArguments => output::closed(
                json,
                if cmd.path == "run" {
                    "Native run requires a service, bounded arguments and an optional absolute workdir."
                } else {
                    "Native exec requires one service and bounded command arguments with an optional absolute workdir."
                },
            ),
            Self::SnapshotService => output::closed(
                json,
                "Native logs require one service, --no-follow and --tail 1..1000.",
            ),
            Self::SnapshotBounds => output::closed(
                json,
                "Native logs require --no-follow and --tail 1..1000 for a snapshot.",
            ),
            Self::TargetedStart if authored => output::failure(
                json,
                "E_NATIVE_PROJECT_UNSUPPORTED",
                authored::TARGETED_START,
            ),
            Self::TargetedStart => output::failure(
                json,
                "E_USAGE",
                "A Direct VM starts the whole project. Run `hack up` without service names.",
            ),
            Self::RemoveData if json && !cmd.flag("yes") => output::failure(
                true,
                "E_INTERACTIVE_REQUIRED",
                "Removing native project data requires confirmation. Re-run with --remove-data --yes to confirm non-interactively.",
            ),
            Self::RemoveData => output::closed(
                json,
                "Direct VM volume removal is not supported. The project and its data were retained.",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn reject(args: &[&str]) -> Option<Refusal> {
        let cmd = crate::cli::CLI
            .parse(&args.iter().copied().map(Into::into).collect::<Vec<_>>())
            .unwrap();
        Refusal::select(&cmd)
    }

    #[test]
    fn selected_start_requires_a_direct_owner_but_restart_is_always_project_wide() {
        for args in [
            &["up", "web"][..],
            &["up", "-d", "web", "db", "--json"],
            &["up", "--branch", "copy", "db", "--profile", "ui"],
        ] {
            let refused = reject(args).unwrap();
            assert!(matches!(refused, Refusal::TargetedStart));
            assert!(refused.needs_direct_run());
        }
        assert!(!reject(&["restart", "web"]).unwrap().needs_direct_run());
        let target = reject(&["up", "--target", "other", "web"]).unwrap();
        assert!(!target.needs_direct_run());
    }

    #[test]
    fn snapshot_counts_use_the_cli_number_syntax_before_enforcing_bounds() {
        use super::super::Operation;
        for (raw, expected) in [
            ("1", Some(1)),
            ("0010", Some(10)),
            (" 2.5e1 ", Some(25)),
            ("0x19", Some(25)),
            ("1e3", Some(1000)),
            ("bad", Some(200)),
            ("0", None),
            ("-1", None),
            ("2.5", None),
            ("1001", None),
        ] {
            let args = ["logs", "--no-follow", &format!("--tail={raw}"), "web"];
            let cmd = crate::cli::CLI.parse(&args.map(Into::into)).unwrap();
            if let Some(tail) = expected {
                assert!(Refusal::select(&cmd).is_none());
                assert_eq!(
                    Operation::select(&cmd),
                    Some(Operation::Logs {
                        service: Some("web"),
                        tail
                    })
                );
            } else {
                assert_eq!(Operation::select(&cmd), None);
                assert!(matches!(
                    Refusal::select(&cmd),
                    Some(Refusal::SnapshotBounds)
                ));
            }
        }
        assert!(
            reject(&["logs", "--tail", "0", "--no-follow"])
                .unwrap()
                .needs_direct_run()
        );
        assert!(reject(&["logs", "--tail", "0", "--follow"]).is_none());
        assert!(matches!(
            reject(&["logs", "--tail", "0", "--no-follow", "--pretty"]),
            Some(Refusal::Usage(_))
        ));
    }

    #[test]
    fn lifecycle_refusals_distinguish_selection_and_removal() {
        for args in [
            &["down", "--timeout", "0"][..],
            &["down", "--service", "web"],
            &["down", "--yes"],
            &["down", "--profile", "web"],
            &["down", "--target", "auto"],
            &["down", "--recover", "--remove-data"],
            &["down", "--remove-data", "--prune-caches"],
            &["up", "--use", "db=other"],
            &["up", "--offline", "--refresh-images"],
            &["logs", "--pretty"],
            &["logs", "--no-follow", "--timestamps"],
            &["ps", "--profile", "web"],
            &[
                "restart",
                "--expect-compose-project",
                "web",
                "--target",
                "local",
            ],
        ] {
            assert!(matches!(reject(args), Some(Refusal::Usage(_))), "{args:?}");
        }
        for args in [
            &["restart", "web"][..],
            &["up", "--target", "local"],
            &["restart", "--target", "auto"],
        ] {
            assert!(matches!(reject(args), Some(Refusal::Coded(_))), "{args:?}");
        }
        for args in [
            &["down", "--remove-data"][..],
            &["down", "--remove-data", "--yes", "--json"],
        ] {
            assert!(matches!(reject(args), Some(Refusal::RemoveData)));
        }
        for args in [
            &["restart", "--wait"][..],
            &["up", "--profile", "web"],
            &["down", "--recover"],
            &["exec", "app", "--", "ps", "--target", "local"],
            &["ps", "--wide"],
            &["logs", "--follow", "--timestamps"],
        ] {
            assert!(reject(args).is_none(), "{args:?}");
        }
    }
}
