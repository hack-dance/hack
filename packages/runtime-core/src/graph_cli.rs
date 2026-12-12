#[cfg(target_os = "macos")]
mod environment;
#[cfg(feature = "native-config-plan")]
mod native;
mod normalized;
mod one_off;
#[cfg(target_os = "macos")]
mod relay;
#[cfg(test)]
mod restore_tests;
mod routes;
mod service_io;
use hack_runtime_core::{
    Candidate, CandidateError,
    project::{PlanOptions, execution::Condition},
    provider::graph,
};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, time::Duration};
#[cfg(target_os = "macos")]
fn finish_owner_input(span: Option<hack_runtime_core::timings::Span>) {
    if let Some(span) = span {
        span.finish(
            hack_runtime_core::timings::Outcome::Ok,
            false,
            None,
            Default::default(),
        );
    }
}

fn invalid() -> CandidateError {
    CandidateError::new(
        "graph_arguments",
        "Use graph run|restart|restore with --project, --file, --expect-plan, --run-id and --ready service=started|healthy|completed; planning actions accept optional --branch <canonical-lowercase-dns-label>. Source mounts may select --source-revision. Fresh run/serve may explicitly select --release-initializer-cache service for quiescent guest page/dentry cache release (package contents retained); explicit --live-source binds directory mounts to that initial acknowledged workspace revision; inspect/reconcile/cleanup/archive/export/reconcile-export/prune/clear-failure-after-started require --run-id. Cleanup alone may use --remove-data. foreground-owner --run-id selects a run's receipt digest and publication state read-only. retire-unadmitted-owner --run-id --expect-receipt retires a retained restore whose foreground owner died before admission. Dead-owner recover-cleanup and same-boot recover-live-owner require --expect-receipt; retire-recovered-publisher requires --expect-owner. A missing publisher lock requires inspect-missing-publication-lock --run-id and explicitly selected retire-missing-publication-lock --run-id --expect-selection --accept-quiesced-candidate-home. Foreground serve may opt into --auto-dependency-slots for pool-wide transport allocation; serve and serve-restore accept --expect-boot to bind admission to the selected guest boot and --report-started to print a graph_foreground_started line once every service has started, before the ready line, and with it --returned-at-started when the caller returns at that line, so a failure after it is recorded as a failure after started (graph status failed_after_started); dependency-reservations inspects claims and recover-dependency-reservation --run-id --expect-reservation releases a verified dead pre-admission claim. Foreground serve additionally requires --dependencies and --expect-dependencies and accepts explicit --environment-stdin and --route-slot service=index|auto for reviewed local routes; dependency-plan requires --dependencies; dependency-discover requires --host-port and exactly one of --executable or --ancestor-pid; owner-status requires --run-id. Fresh foreground owner-restore requires exactly --run-id, --expect-plan, --expect-generation and --environment-stdin, plus optional --json. Bridge reservation requires --run-id, --service, --slot and --expect-generation; start/release require --run-id, --slot and --expect-reservation. bridges/reconcile-bridges require --run-id. Foreground publish-bridge requires --run-id, --slot, --expect-reservation and exactly one of --port or --unix (no --json); --unix accepts up to eight --hostname claims, and it waits up to 30 s for the provider lease while sibling publishers hold it; unpublish-bridge requires --run-id and --expect-reservation.",
    )
}
pub fn command(candidate: &Candidate, args: &[&str]) -> Result<Value, CandidateError> {
    let Some((action, args)) = args.split_first() else {
        return Err(invalid());
    };
    #[cfg(target_os = "macos")]
    let owner_input = if matches!(*action, "serve" | "serve-restore") {
        use hack_runtime_core::timings::{self, Step};
        timings::start(Step::GraphOwnerInput, None)
    } else {
        None
    };
    #[cfg(feature = "native-config-plan")]
    if *action == "native" {
        return native::command(candidate, args);
    }
    if *action == "clear-failure-after-started" {
        let run = match *args {
            ["--run-id", run] | ["--run-id", run, "--json"]
                if run.len() == 32
                    && run
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
            {
                run
            }
            _ => return Err(invalid()),
        };
        return graph::clear_failure_after_started(candidate, run);
    }
    if *action == "sleep" {
        let run = match *args {
            ["--run-id", run] | ["--run-id", run, "--json"]
                if run.len() == 32
                    && run
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
            {
                run
            }
            _ => return Err(invalid()),
        };
        return graph::sleep(candidate, run);
    }
    if *action == "wake" {
        let mut run: Option<&str> = None;
        let mut json_flag = false;
        let mut expected = BTreeMap::<String, String>::new();
        let mut idx = 0usize;
        while idx < args.len() {
            match args[idx] {
                "--run-id" => {
                    let Some(value) = args.get(idx + 1).copied() else {
                        return Err(invalid());
                    };
                    if run.is_some()
                        || value.len() != 32
                        || !value
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    {
                        return Err(invalid());
                    }
                    run = Some(value);
                    idx += 2;
                }
                "--expect-container" => {
                    let Some(pair) = args.get(idx + 1).copied() else {
                        return Err(invalid());
                    };
                    let Some((service, id)) = pair.split_once('=') else {
                        return Err(invalid());
                    };
                    let valid_service = !service.is_empty()
                        && service.len() <= 128
                        && service
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
                    let valid_id = id.len() == 64
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
                    if !valid_service
                        || !valid_id
                        || expected.len() >= 32
                        || expected.insert(service.to_owned(), id.to_owned()).is_some()
                    {
                        return Err(invalid());
                    }
                    idx += 2;
                }
                "--json" => {
                    if json_flag {
                        return Err(invalid());
                    }
                    json_flag = true;
                    idx += 1;
                }
                _ => return Err(invalid()),
            }
        }
        let Some(run) = run else {
            return Err(invalid());
        };
        let expected_ref = (!expected.is_empty()).then_some(&expected);
        return graph::wake_with_expected(candidate, run, expected_ref);
    }
    if *action == "inspect-shutdown-rebase" {
        let run = match *args {
            ["--run-id", run] | ["--run-id", run, "--json"] => run,
            _ => return Err(invalid()),
        };
        return graph::inspect_shutdown_rebase(candidate, run);
    }
    if *action == "recover-shutdown-rebase" {
        let (run, expected) = match *args {
            ["--run-id", run, "--expect-selection", expected]
            | ["--run-id", run, "--expect-selection", expected, "--json"] => (run, expected),
            _ => return Err(invalid()),
        };
        return graph::recover_shutdown_rebase(candidate, run, expected);
    }
    if *action == "inspect-interrupted-start-cleanup" {
        let run = match *args {
            ["--run-id", run] | ["--run-id", run, "--json"] => run,
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::inspect_interrupted_start_cleanup(candidate, run);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = run;
            return Err(invalid());
        }
    }
    if *action == "recover-interrupted-start-cleanup" {
        let (run, expected) = match *args {
            [
                "--run-id",
                run,
                "--expect-selection",
                expected,
                "--retain-data",
            ]
            | [
                "--run-id",
                run,
                "--expect-selection",
                expected,
                "--retain-data",
                "--json",
            ] => (run, expected),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::recover_interrupted_start_cleanup(candidate, run, expected);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, expected);
            return Err(invalid());
        }
    }
    if *action == "release-acknowledged-dependencies" {
        let (run, owner, receipt, publisher, reservation) = match *args {
            [
                "--run-id",
                run,
                "--expect-owner",
                owner,
                "--expect-receipt",
                receipt,
                "--expect-publisher",
                publisher,
                "--expect-reservation",
                reservation,
            ]
            | [
                "--run-id",
                run,
                "--expect-owner",
                owner,
                "--expect-receipt",
                receipt,
                "--expect-publisher",
                publisher,
                "--expect-reservation",
                reservation,
                "--json",
            ] => (run, owner, receipt, publisher, reservation),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::release_acknowledged_dependencies(
                candidate,
                graph::AcknowledgedPublisherSelection {
                    run,
                    owner,
                    receipt_sha256: receipt,
                    publisher_sha256: publisher,
                },
                reservation,
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, owner, receipt, publisher, reservation);
            return Err(invalid());
        }
    }
    if *action == "foreground-owner" {
        let run = match *args {
            ["--run-id", run] | ["--run-id", run, "--json"] => run,
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::foreground_owner(candidate, run);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = run;
            return Err(invalid());
        }
    }
    if *action == "retire-unadmitted-owner" {
        let (run, expected) = match *args {
            ["--run-id", run, "--expect-receipt", expected]
            | ["--run-id", run, "--expect-receipt", expected, "--json"] => (run, expected),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::retire_unadmitted_owner(candidate, run, expected);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, expected);
            return Err(CandidateError::new(
                "unsupported_host",
                "Foreground owner retirement requires macOS.",
            ));
        }
    }
    if *action == "retire-acknowledged-publisher" {
        let (run, owner, receipt, publisher) = match *args {
            [
                "--run-id",
                run,
                "--expect-owner",
                owner,
                "--expect-receipt",
                receipt,
                "--expect-publisher",
                publisher,
            ]
            | [
                "--run-id",
                run,
                "--expect-owner",
                owner,
                "--expect-receipt",
                receipt,
                "--expect-publisher",
                publisher,
                "--json",
            ] => (run, owner, receipt, publisher),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::retire_acknowledged_publisher(
                candidate,
                graph::AcknowledgedPublisherSelection {
                    run,
                    owner,
                    receipt_sha256: receipt,
                    publisher_sha256: publisher,
                },
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, owner, receipt, publisher);
            return Err(invalid());
        }
    }
    if *action == "inspect-missing-publication-lock" {
        let run = match *args {
            ["--run-id", run] | ["--run-id", run, "--json"] => run,
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::inspect_missing_publication_lock(candidate, run);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = run;
            return Err(invalid());
        }
    }
    if *action == "retire-missing-publication-lock" {
        let (run, selection) = match *args {
            [
                "--run-id",
                run,
                "--expect-selection",
                selection,
                "--accept-quiesced-candidate-home",
            ]
            | [
                "--run-id",
                run,
                "--expect-selection",
                selection,
                "--accept-quiesced-candidate-home",
                "--json",
            ] => (run, selection),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::retire_missing_publication_lock(candidate, run, selection);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, selection);
            return Err(invalid());
        }
    }
    if *action == "inspect-host-pin-recovery" {
        let run = match *args {
            ["--run-id", run] | ["--run-id", run, "--json"] => run,
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::inspect_host_pin_recovery(candidate, run);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = run;
            return Err(invalid());
        }
    }
    if *action == "recover-host-pins" {
        let (run, expected) = match *args {
            [
                "--run-id",
                run,
                "--expect-selection",
                expected,
                "--accept-legacy-device-rebind",
            ]
            | [
                "--run-id",
                run,
                "--expect-selection",
                expected,
                "--accept-legacy-device-rebind",
                "--json",
            ] => (run, expected),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::recover_host_pins(candidate, run, expected);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, expected);
            return Err(invalid());
        }
    }
    if *action == "inspect-absent-publication-cleanup" {
        let (run, original, inspection) = match *args {
            [
                "--run-id",
                run,
                "--original-owner-file",
                original,
                "--host-inspection-file",
                inspection,
            ]
            | [
                "--run-id",
                run,
                "--original-owner-file",
                original,
                "--host-inspection-file",
                inspection,
                "--json",
            ] => (run, original, inspection),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::inspect_absent_publication_cleanup(
                candidate,
                run,
                Path::new(original),
                Path::new(inspection),
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, original, inspection);
            return Err(invalid());
        }
    }
    if *action == "recover-absent-publication-cleanup" {
        let (run, original, inspection, expected) = match *args {
            [
                "--run-id",
                run,
                "--original-owner-file",
                original,
                "--host-inspection-file",
                inspection,
                "--expect-selection",
                expected,
                "--retain-data",
                "--accept-unpinned-post-reboot",
            ]
            | [
                "--run-id",
                run,
                "--original-owner-file",
                original,
                "--host-inspection-file",
                inspection,
                "--expect-selection",
                expected,
                "--retain-data",
                "--accept-unpinned-post-reboot",
                "--json",
            ] => (run, original, inspection, expected),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::recover_absent_publication_cleanup(
                candidate,
                run,
                expected,
                Path::new(original),
                Path::new(inspection),
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, original, inspection, expected);
            return Err(invalid());
        }
    }
    if *action == "inspect-cache-quarantine" {
        let (run, volume, path) = match *args {
            ["--run-id", run, "--volume", volume, "--path", path]
            | [
                "--run-id",
                run,
                "--volume",
                volume,
                "--path",
                path,
                "--json",
            ] => (run, volume, path),
            _ => return Err(invalid()),
        };
        return graph::inspect_cache_quarantine(
            candidate,
            graph::CacheQuarantineTarget { run, volume, path },
        );
    }
    if *action == "quarantine-cache" || *action == "resolve-cache-quarantine" {
        let (run, volume, path, expected) = match *args {
            [
                "--run-id",
                run,
                "--volume",
                volume,
                "--path",
                path,
                "--expect-selection",
                expected,
            ]
            | [
                "--run-id",
                run,
                "--volume",
                volume,
                "--path",
                path,
                "--expect-selection",
                expected,
                "--json",
            ] => (run, volume, path, expected),
            _ => return Err(invalid()),
        };
        let target = graph::CacheQuarantineTarget { run, volume, path };
        return if *action == "quarantine-cache" {
            graph::quarantine_cache(candidate, target, expected)
        } else {
            graph::resolve_cache_quarantine(candidate, target, expected)
        };
    }
    if *action == "inspect-source-device-rebind" {
        let run = match *args {
            ["--run-id", run] | ["--run-id", run, "--json"] => run,
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::inspect_source_device_rebind(candidate, run);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = run;
            return Err(invalid());
        }
    }
    if *action == "recover-source-device-rebind" {
        let (run, expected) = match *args {
            [
                "--run-id",
                run,
                "--expect-selection",
                expected,
                "--accept-legacy-device-rebind",
            ]
            | [
                "--run-id",
                run,
                "--expect-selection",
                expected,
                "--accept-legacy-device-rebind",
                "--json",
            ] => (run, expected),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::recover_source_device_rebind(candidate, run, expected);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, expected);
            return Err(invalid());
        }
    }
    if ["run-selection", "run-service"].contains(action) {
        return one_off::command(candidate, action, args);
    }
    if ["logs", "exec", "exec-selection"].contains(action) {
        return service_io::command(candidate, action, args);
    }
    if *action == "refresh-dependencies" {
        let run = match *args {
            ["--run-id", run] | ["--run-id", run, "--json"]
                if run.len() == 32
                    && run
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) =>
            {
                run
            }
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::foreground::refresh_dependencies_request(candidate, run);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = run;
            return Err(CandidateError::new(
                "unsupported_host",
                "Dependency refresh requires macOS.",
            ));
        }
    }
    let (arguments, normalized_selection) = crate::normalized_cli::extract(
        args,
        [
            "run",
            "serve",
            "serve-restore",
            "extend",
            "source-compatibility",
        ]
        .contains(action),
    )?;
    if ["source-compatibility", "extend"].contains(action) && normalized_selection.is_none() {
        return Err(invalid());
    }
    let args = arguments.as_slice();
    if *action == "recover-live-owner" {
        let (run, expected) = match *args {
            ["--run-id", run, "--expect-receipt", expected]
            | ["--run-id", run, "--expect-receipt", expected, "--json"] => (run, expected),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return graph::recover_live_owner(candidate, run, expected);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, expected);
            return Err(CandidateError::new(
                "unsupported_host",
                "Same-boot foreground recovery requires macOS.",
            ));
        }
    }
    if *action == "owner-restore" {
        let options = restore_options(args)?;
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::{FromRawFd, OwnedFd};
            // All flags and identities are validated before stdin ownership moves.
            // SAFETY: F_GETFD checks validity without taking ownership.
            if unsafe { libc::fcntl(0, libc::F_GETFD) } < 0 {
                return Err(CandidateError::new(
                    "graph_environment_input",
                    "Private environment input was refused.",
                ));
            }
            // SAFETY: this explicit one-shot operation transfers checked stdin;
            // the private receiver validates descriptor type, bounds and EOF.
            let managed = environment::receive(
                unsafe { OwnedFd::from_raw_fd(0) },
                options.plan,
                options.run,
            )?;
            return graph::foreground::restore_request(
                candidate,
                options.run,
                options.plan,
                options.generation,
                &managed,
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (options.run, options.plan, options.generation);
            return Err(CandidateError::new(
                "unsupported_host",
                "Foreground graph restore requires macOS.",
            ));
        }
    }
    if ["dependency-reservations", "recover-dependency-reservation"].contains(action) {
        #[cfg(target_os = "macos")]
        {
            return match (*action, args) {
                ("dependency-reservations", [] | ["--json"]) => {
                    graph::dependency_reservations(candidate)
                }
                (
                    "recover-dependency-reservation",
                    ["--run-id", run, "--expect-reservation", expected]
                    | ["--run-id", run, "--expect-reservation", expected, "--json"],
                ) => graph::recover_dependency_reservation(candidate, run, expected),
                _ => Err(invalid()),
            };
        }
        #[cfg(not(target_os = "macos"))]
        return Err(CandidateError::new(
            "unsupported_host",
            "Dependency reservations require macOS.",
        ));
    }
    if *action == "dependency-check" {
        let (pid, port) = match *args {
            ["--host-pid", pid, "--host-port", port]
            | ["--host-pid", pid, "--host-port", port, "--json"] => (
                pid.parse::<i32>().map_err(|_| invalid())?,
                port.parse::<u16>().map_err(|_| invalid())?,
            ),
            _ => return Err(invalid()),
        };
        if pid <= 1 || port == 0 {
            return Err(invalid());
        }
        // Observation only: no VM/provider or durable dependency authority.
        hack_runtime_core::provider::host_endpoint::HostEndpoint::capture(pid, port)?;
        return Ok(serde_json::json!({"listener_confirmed": true}));
    }
    if *action == "dependency-plan" {
        let path = match *args {
            ["--dependencies", path] | ["--dependencies", path, "--json"] => Path::new(path),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return relay::plan(path);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = path;
            return Err(CandidateError::new(
                "unsupported_host",
                "Graph dependency ownership requires macOS.",
            ));
        }
    }
    if *action == "dependency-discover"
        && matches!(
            *args,
            ["--host-port", _, "--ancestor-pid", _]
                | ["--host-port", _, "--ancestor-pid", _, "--json"]
        )
    {
        let port = args[1].parse::<u16>().map_err(|_| invalid())?;
        let ancestor = args[3].parse::<i32>().map_err(|_| invalid())?;
        #[cfg(target_os = "macos")]
        {
            return relay::discover_descendant(port, ancestor);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (port, ancestor);
            return Err(CandidateError::new(
                "unsupported_host",
                "Graph dependency discovery requires macOS.",
            ));
        }
    }
    if *action == "dependency-discover" {
        let (port, executable) = match *args {
            ["--host-port", port, "--executable", executable]
            | ["--host-port", port, "--executable", executable, "--json"] => (
                port.parse::<u16>().map_err(|_| invalid())?,
                Path::new(executable),
            ),
            _ => return Err(invalid()),
        };
        #[cfg(target_os = "macos")]
        {
            return relay::discover(executable, port);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (port, executable);
            return Err(CandidateError::new(
                "unsupported_host",
                "Graph dependency discovery requires macOS.",
            ));
        }
    }
    if *action == "storage-inventory" {
        return if args.is_empty() || *args == ["--json"] {
            graph::storage_inventory(candidate)
        } else {
            Err(invalid())
        };
    }
    if ![
        "run",
        "serve",
        "serve-restore",
        "source-compatibility",
        "extend",
        "restore-selection",
        "retained-preflight",
        "owner-status",
        "observe",
        "status",
        "restart",
        "restore",
        "inspect",
        "reconcile",
        "cleanup",
        "recover-cleanup",
        "retire-recovered-publisher",
        "archive",
        "export",
        "reconcile-export",
        "prune",
        "retire-pruned-host-roots",
        "reserve-bridge",
        "release-bridge",
        "start-bridge",
        "publish-bridge",
        "unpublish-bridge",
        "bridges",
        "reconcile-bridges",
    ]
    .contains(action)
    {
        return Err(invalid());
    }
    let mut singles = BTreeMap::new();
    let mut readiness = BTreeMap::new();
    let mut route_slots = BTreeMap::new();
    let mut release_initializer_cache = std::collections::BTreeSet::new();
    let mut profiles = Vec::new();
    let mut remove_data = false;
    let mut retained_only = false;
    let mut cancel_append = false;
    let mut environment_stdin = false;
    let mut automatic_dependency_slots = false;
    let mut report_started = false;
    let mut returned_at_started = false;
    let mut restart_in_place = false;
    let mut live_source = false;
    let mut shared_source = false;
    let mut json = false;
    let mut startup_wait = false;
    let mut unix = false;
    let mut hostnames = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let key = args[index];
        index += 1;
        if key == "--startup-wait" {
            if *action != "inspect" || startup_wait {
                return Err(invalid());
            }
            startup_wait = true;
            continue;
        }
        if key == "--shared-source" {
            if shared_source
                || live_source
                || ![
                    "run",
                    "serve",
                    "serve-restore",
                    "extend",
                    "restart",
                    "restore",
                ]
                .contains(action)
            {
                return Err(invalid());
            }
            shared_source = true;
            continue;
        }
        if key == "--live-source" {
            if live_source
                || shared_source
                || ![
                    "run",
                    "serve",
                    "serve-restore",
                    "extend",
                    "restart",
                    "restore",
                ]
                .contains(action)
            {
                return Err(invalid());
            }
            live_source = true;
            continue;
        }
        if key == "--auto-dependency-slots" {
            if automatic_dependency_slots || !["serve", "serve-restore"].contains(action) {
                return Err(invalid());
            }
            automatic_dependency_slots = true;
            continue;
        }
        if key == "--report-started" {
            if report_started || !["serve", "serve-restore"].contains(action) {
                return Err(invalid());
            }
            report_started = true;
            continue;
        }
        if key == "--restart-in-place" {
            if restart_in_place || *action != "extend" {
                return Err(invalid());
            }
            restart_in_place = true;
            continue;
        }
        if key == "--returned-at-started" {
            if returned_at_started || !["serve", "serve-restore"].contains(action) {
                return Err(invalid());
            }
            returned_at_started = true;
            continue;
        }
        if key == "--environment-stdin" {
            if environment_stdin || !["serve", "serve-restore", "extend"].contains(action) {
                return Err(invalid());
            }
            environment_stdin = true;
            continue;
        }
        if key == "--unix" {
            if unix || *action != "publish-bridge" {
                return Err(invalid());
            }
            unix = true;
            continue;
        }
        if key == "--json" {
            if json {
                return Err(invalid());
            }
            json = true;
            continue;
        }
        if key == "--remove-data" {
            if remove_data || *action != "cleanup" {
                return Err(invalid());
            }
            remove_data = true;
            continue;
        }
        if key == "--retained-only" {
            if retained_only || *action != "cleanup" {
                return Err(invalid());
            }
            retained_only = true;
            continue;
        }
        if key == "--cancel-append" {
            if cancel_append || *action != "cleanup" {
                return Err(invalid());
            }
            cancel_append = true;
            continue;
        }
        let value = *args.get(index).ok_or_else(invalid)?;
        index += 1;
        if key == "--release-initializer-cache" && ["run", "serve"].contains(action) {
            if release_initializer_cache.len() >= 32
                || value.is_empty()
                || value.len() > 64
                || !value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                || !release_initializer_cache.insert(value.to_owned())
            {
                return Err(invalid());
            }
        } else if key == "--route-slot" && ["serve", "serve-restore", "extend"].contains(action) {
            routes::insert(&mut route_slots, value)?;
        } else if key == "--hostname" && *action == "publish-bridge" {
            if hostnames.len() >= 8 {
                return Err(invalid());
            }
            hostnames.push(
                hack_runtime_core::provider::publication::normalize_hostname(value)
                    .map_err(|_| invalid())?,
            );
        } else if key == "--ready"
            && [
                "run",
                "serve",
                "serve-restore",
                "extend",
                "restart",
                "restore",
            ]
            .contains(action)
        {
            let (service, condition) = value.split_once('=').ok_or_else(invalid)?;
            let condition = match condition {
                "started" => Condition::Started,
                "healthy" => Condition::Healthy,
                "completed" => Condition::Completed,
                _ => return Err(invalid()),
            };
            if readiness.insert(service.to_owned(), condition).is_some() {
                return Err(invalid());
            }
        } else if key == "--profile"
            && [
                "run",
                "serve",
                "serve-restore",
                "source-compatibility",
                "extend",
                "restart",
                "restore",
            ]
            .contains(action)
        {
            profiles.push(value.to_owned());
        } else if ([
            "reserve-bridge",
            "release-bridge",
            "start-bridge",
            "publish-bridge",
        ]
        .contains(action)
            && key == "--slot")
            || (*action == "reserve-bridge" && ["--service", "--expect-generation"].contains(&key))
            || ([
                "release-bridge",
                "start-bridge",
                "publish-bridge",
                "unpublish-bridge",
            ]
            .contains(action)
                && key == "--expect-reservation")
            || (*action == "publish-bridge" && key == "--port")
            || (["serve", "serve-restore"].contains(action)
                && ["--dependencies", "--expect-dependencies", "--expect-boot"].contains(&key))
            || (["serve-restore", "extend"].contains(action) && key == "--expect-generation")
            || (*action == "extend"
                && [
                    "--combined-plan",
                    "--combined-normalized-sha256",
                    "--combined-normalized-file",
                    "--cancel-wait-ms",
                ]
                .contains(&key))
            || (*action == "recover-cleanup" && key == "--expect-receipt")
            || (*action == "retire-recovered-publisher" && key == "--expect-owner")
            || key == "--run-id"
            || ([
                "run",
                "serve",
                "serve-restore",
                "source-compatibility",
                "extend",
                "restart",
                "restore",
            ]
            .contains(action)
                && [
                    "--project",
                    "--branch",
                    "--file",
                    "--expect-plan",
                    "--source-revision",
                    "--timeout-seconds",
                ]
                .contains(&key))
        {
            if singles.insert(key, value).is_some() {
                return Err(invalid());
            }
        } else {
            return Err(invalid());
        }
    }
    // `up` returns at the started line only when the owner prints it.
    if returned_at_started && !report_started {
        return Err(invalid());
    }
    if live_source && normalized_selection.is_some() {
        return Err(CandidateError::new(
            "normalized_live_source_unsupported",
            "Normalized graphs currently require immutable source; live source is not supported.",
        ));
    }
    if let Some(branch) = singles.get("--branch") {
        hack_runtime_core::validate_branch(branch)?;
    }
    if live_source && !singles.contains_key("--source-revision") {
        return Err(invalid());
    }
    let run = *singles.get("--run-id").ok_or_else(invalid)?;
    let encode = |v| {
        serde_json::to_value(v)
            .map_err(|_| CandidateError::new("graph_output", "Cannot encode graph receipt."))
    };
    match *action {
        "retained-preflight" => {
            if singles.len() != 1 || remove_data || !readiness.is_empty() || !profiles.is_empty() {
                return Err(invalid());
            }
            #[cfg(target_os = "macos")]
            {
                graph::retained_startup_preflight(candidate, run)
            }
            #[cfg(not(target_os = "macos"))]
            {
                Err(CandidateError::new(
                    "unsupported_host",
                    "Retained foreground startup requires macOS.",
                ))
            }
        }
        "restore-selection" => {
            #[cfg(target_os = "macos")]
            {
                graph::foreground::restore_selection(candidate, run)
            }
            #[cfg(not(target_os = "macos"))]
            {
                Err(invalid())
            }
        }
        "reserve-bridge" => serde_json::to_value(graph::reserve_bridge(
            candidate,
            graph::ReserveBridgeOptions {
                run,
                service: singles.get("--service").copied().ok_or_else(invalid)?,
                slot: singles
                    .get("--slot")
                    .ok_or_else(invalid)?
                    .parse()
                    .map_err(|_| invalid())?,
                expected_generation: singles
                    .get("--expect-generation")
                    .copied()
                    .ok_or_else(invalid)?,
            },
        )?)
        .map_err(|_| invalid()),
        "publish-bridge" => {
            if json || unix == singles.contains_key("--port") || (!unix && !hostnames.is_empty()) {
                return Err(invalid());
            }
            graph::publish_bridge(
                candidate,
                run,
                singles
                    .get("--slot")
                    .ok_or_else(invalid)?
                    .parse()
                    .map_err(|_| invalid())?,
                singles
                    .get("--expect-reservation")
                    .copied()
                    .ok_or_else(invalid)?,
                singles
                    .get("--port")
                    .map(|value| value.parse().map_err(|_| invalid()))
                    .transpose()?,
                &hostnames,
            )?;
            unreachable!("successful publication replaces the foreground process")
        }
        "unpublish-bridge" => {
            hack_runtime_core::provider::publication::unpublish(
                candidate,
                run,
                singles
                    .get("--expect-reservation")
                    .copied()
                    .ok_or_else(invalid)?,
            )?;
            Ok(serde_json::json!({"run":run,"unpublished":true}))
        }
        "start-bridge" => serde_json::to_value(graph::start_bridge(
            candidate,
            run,
            singles
                .get("--slot")
                .ok_or_else(invalid)?
                .parse()
                .map_err(|_| invalid())?,
            singles
                .get("--expect-reservation")
                .copied()
                .ok_or_else(invalid)?,
        )?)
        .map_err(|_| invalid()),
        "release-bridge" => graph::release_bridge(
            candidate,
            run,
            singles
                .get("--slot")
                .ok_or_else(invalid)?
                .parse()
                .map_err(|_| invalid())?,
            singles
                .get("--expect-reservation")
                .copied()
                .ok_or_else(invalid)?,
        ),
        "bridges" => graph::inspect_bridges(candidate, run),
        "reconcile-bridges" => graph::reconcile_bridges(candidate, run),
        "prune" => graph::prune(candidate, run),
        "retire-pruned-host-roots" => {
            #[cfg(target_os = "macos")]
            {
                graph::retire_pruned(candidate, run)
            }
            #[cfg(not(target_os = "macos"))]
            {
                Err(invalid())
            }
        }
        "reconcile-export" => graph::reconcile_export(candidate, run),
        "inspect" => serde_json::to_value(graph::inspect_with_startup_wait(
            candidate,
            run,
            startup_wait,
        )?)
        .map_err(|_| CandidateError::new("graph_output", "Cannot encode graph snapshot.")),
        "status" => {
            #[cfg(target_os = "macos")]
            {
                serde_json::to_value(graph::status::inspect(candidate, run)?).map_err(|_| invalid())
            }
            #[cfg(not(target_os = "macos"))]
            {
                Err(invalid())
            }
        }
        "observe" => {
            #[cfg(target_os = "macos")]
            {
                graph::observe(candidate, run)
            }
            #[cfg(not(target_os = "macos"))]
            {
                Err(invalid())
            }
        }
        "export" => serde_json::to_value(graph::export(candidate, run)?)
            .map_err(|_| CandidateError::new("graph_output", "Cannot encode graph export.")),
        "archive" => encode(graph::archive(candidate, run)?),
        "reconcile" => encode(graph::reconcile(candidate, run)?),
        "owner-status" => {
            #[cfg(target_os = "macos")]
            {
                graph::foreground::request(candidate, run, None)
            }
            #[cfg(not(target_os = "macos"))]
            {
                Err(CandidateError::new(
                    "unsupported_host",
                    "Graph dependency ownership requires macOS.",
                ))
            }
        }
        "recover-cleanup" => {
            let expected = *singles.get("--expect-receipt").ok_or_else(invalid)?;
            #[cfg(target_os = "macos")]
            {
                graph::recover_cleanup(candidate, run, expected)
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = expected;
                Err(invalid())
            }
        }
        "retire-recovered-publisher" => {
            let expected = *singles.get("--expect-owner").ok_or_else(invalid)?;
            #[cfg(target_os = "macos")]
            {
                graph::retire_recovered_publisher(candidate, run, expected)
            }
            #[cfg(not(target_os = "macos"))]
            {
                let _ = expected;
                Err(invalid())
            }
        }
        "cleanup" => {
            if cancel_append {
                if remove_data || retained_only {
                    return Err(invalid());
                }
                #[cfg(target_os = "macos")]
                return graph::foreground::cancel_append_request(candidate, run);
                #[cfg(not(target_os = "macos"))]
                return Err(invalid());
            }
            // Stopped-only data removal never reaches a live owner, so a graph
            // restored after the caller confirmed it stopped is never stopped by it.
            if retained_only && !remove_data {
                return Err(invalid());
            }
            #[cfg(target_os = "macos")]
            if graph::foreground_owned(candidate, run)? {
                return if retained_only {
                    graph::foreground::remove_retained_data(candidate, run)
                } else {
                    graph::foreground::cleanup_request(candidate, run, remove_data)
                };
            }
            if retained_only {
                return encode(graph::remove_retained_data(candidate, run)?);
            }
            encode(graph::cleanup(candidate, run, remove_data)?)
        }
        _ => {
            let project = *singles.get("--project").ok_or_else(invalid)?;
            let file = *singles.get("--file").ok_or_else(invalid)?;
            let expected = *singles.get("--expect-plan").ok_or_else(invalid)?;
            let timeout = singles
                .get("--timeout-seconds")
                .map(|s| s.parse::<u64>().map_err(|_| invalid()))
                .transpose()?
                .unwrap_or(30);
            let values = BTreeMap::new();
            let options = graph::RunOptions {
                routing_enrolled: !route_slots.is_empty(),
                loopback_ports: ["serve", "serve-restore", "extend"].contains(action),
                project: PlanOptions {
                    branch: singles.get("--branch").copied(),
                    project: Path::new(project),
                    compose_file: Path::new(file),
                    profiles: &profiles,
                },
                expected_plan: expected,
                source_revision: singles.get("--source-revision").copied(),
                live_source,
                shared_source,
                release_initializer_cache,
                non_secret_values: &values,
                readiness: &readiness,
                run_id: run,
                timeout: Duration::from_secs(timeout),
            };
            if let Some(selection) = &normalized_selection {
                let input = selection.load()?;
                let compose = input.options(PlanOptions {
                    branch: options.project.branch,
                    project: options.project.project,
                    compose_file: options.project.compose_file,
                    profiles: options.project.profiles,
                });
                #[cfg(target_os = "macos")]
                finish_owner_input(owner_input);
                return normalized::command(
                    candidate,
                    action,
                    graph::NormalizedRunOptions {
                        run: options,
                        compose,
                    },
                    &singles,
                    &route_slots,
                    normalized::ServeFlags {
                        environment_stdin,
                        automatic_dependency_slots,
                        report_started,
                        returned_at_started,
                        restart_in_place,
                    },
                );
            }
            if ["serve-restore", "source-compatibility"].contains(action) {
                return Err(invalid());
            }
            if *action == "serve" {
                #[cfg(target_os = "macos")]
                {
                    // Refuse stale or non-executable input before constructing relay owners.
                    // Graph execution still recompiles at its own admission boundary.
                    let managed = if environment_stdin {
                        use std::os::fd::{FromRawFd, OwnedFd};
                        // SAFETY: F_GETFD checks descriptor validity without taking ownership.
                        if unsafe { libc::fcntl(0, libc::F_GETFD) } < 0 {
                            return Err(CandidateError::new(
                                "graph_environment_input",
                                "Private environment input was refused.",
                            ));
                        }
                        // SAFETY: the explicit flag transfers checked stdin ownership once.
                        // The receiver validates its type, byte budget and EOF.
                        Some(environment::receive(
                            unsafe { OwnedFd::from_raw_fd(0) },
                            expected,
                            run,
                        )?)
                    } else {
                        None
                    };
                    let plan_options = PlanOptions {
                        branch: options.project.branch,
                        project: options.project.project,
                        compose_file: options.project.compose_file,
                        profiles: options.project.profiles,
                    };
                    let inputs = if let Some(managed) = &managed {
                        hack_runtime_core::project::inputs::compile_scoped(
                            candidate,
                            plan_options,
                            expected,
                            options.non_secret_values,
                            managed.values(),
                        )?
                        .executable
                    } else {
                        hack_runtime_core::project::inputs::compile(
                            candidate,
                            plan_options,
                            expected,
                            options.non_secret_values,
                        )?
                    };
                    if let Some(managed) = &managed {
                        managed.remaining()?;
                    }
                    let mut runtime = relay::runtime(
                        candidate,
                        Path::new(singles.get("--dependencies").copied().ok_or_else(invalid)?),
                        expected,
                        singles
                            .get("--expect-dependencies")
                            .copied()
                            .ok_or_else(invalid)?,
                        &inputs,
                        relay::RunScope {
                            id: run,
                            automatic_slots: automatic_dependency_slots,
                            expected_boot: singles.get("--expect-boot").copied(),
                        },
                    )?;
                    runtime.report_started(report_started);
                    runtime.returned_at_started(returned_at_started);
                    finish_owner_input(owner_input);
                    return encode(if let Some(managed) = &managed {
                        graph::foreground::serve_with_routes(
                            candidate,
                            options,
                            runtime,
                            graph::ManagedInput {
                                values: managed.values(),
                                files: managed.files(),
                            },
                            managed.deadline(),
                            &route_slots,
                        )?
                    } else {
                        graph::foreground::serve_with_routes(
                            candidate,
                            options,
                            runtime,
                            graph::ManagedInput {
                                values: &BTreeMap::new(),
                                files: &graph::ManagedFiles::new(),
                            },
                            std::time::Instant::now() + Duration::from_secs(120),
                            &route_slots,
                        )?
                    });
                }
                #[cfg(not(target_os = "macos"))]
                {
                    return Err(CandidateError::new(
                        "unsupported_host",
                        "Graph dependency ownership requires macOS.",
                    ));
                }
            }
            encode(if *action == "run" {
                graph::run(candidate, options)?
            } else if *action == "restore" {
                graph::restore(candidate, options)?
            } else {
                graph::restart(candidate, options)?
            })
        }
    }
}

struct RestoreOptions<'a> {
    run: &'a str,
    plan: &'a str,
    generation: &'a str,
}
fn restore_options<'a>(args: &[&'a str]) -> Result<RestoreOptions<'a>, CandidateError> {
    let mut run = None;
    let mut plan = None;
    let mut generation = None;
    let mut environment = false;
    let mut json = false;
    let mut arguments = args.iter().copied();
    while let Some(flag) = arguments.next() {
        match flag {
            "--run-id" if run.is_none() => run = Some(arguments.next().ok_or_else(invalid)?),
            "--expect-plan" if plan.is_none() => plan = Some(arguments.next().ok_or_else(invalid)?),
            "--expect-generation" if generation.is_none() => {
                generation = Some(arguments.next().ok_or_else(invalid)?)
            }
            "--environment-stdin" if !environment => environment = true,
            "--json" if !json => json = true,
            _ => return Err(invalid()),
        }
    }
    let options = RestoreOptions {
        run: run.ok_or_else(invalid)?,
        plan: plan.ok_or_else(invalid)?,
        generation: generation.ok_or_else(invalid)?,
    };
    let valid = |value: &str, length: usize| {
        value.len() == length
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    if !environment
        || !valid(options.run, 32)
        || !valid(options.plan, 64)
        || !valid(options.generation, 64)
    {
        return Err(invalid());
    }
    Ok(options)
}
