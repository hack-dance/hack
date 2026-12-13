//! Fresh normalized admission; public bytes and private stdin retain separate lifetimes.
use super::{BTreeMap, Candidate, CandidateError, graph};
use serde_json::Value;
use std::time::{Duration, Instant};

#[cfg(any(test, target_os = "macos"))]
fn append_cancel_wait(wait_ms: Option<&str>, selected: usize) -> Result<Duration, CandidateError> {
    const OVERHEAD_MS: u64 = 45_000;
    const MAX_STOP_MS: u64 = 30_000;
    const MAX_SERVICES: usize = 32;
    let max_ms = OVERHEAD_MS + selected.min(MAX_SERVICES) as u64 * MAX_STOP_MS;
    // Direct runtime callers lack the frontend's observations of running containers.
    let ms = match wait_ms {
        None => max_ms,
        Some(value) => value
            .parse::<u64>()
            .ok()
            .filter(|ms| (OVERHEAD_MS..=max_ms).contains(ms))
            .ok_or_else(super::invalid)?,
    };
    Ok(Duration::from_millis(ms))
}

/// The boolean `serve` / `serve-restore` options.
pub(super) struct ServeFlags {
    pub environment_stdin: bool,
    pub automatic_dependency_slots: bool,
    /// `--report-started`: the owner prints `graph_foreground_started` first.
    pub report_started: bool,
    /// `--returned-at-started` (only with `report_started`): the caller returned at
    /// that line, so a later failure is recorded as a failure after started.
    pub returned_at_started: bool,
    /// `--restart-in-place` (extend only): stop and resume every owned service
    /// in place under the live owner, refusing before any effect unless the
    /// graph and its inputs are exactly unchanged.
    pub restart_in_place: bool,
}

pub(super) fn command(
    candidate: &Candidate,
    action: &str,
    options: graph::NormalizedRunOptions<'_>,
    singles: &BTreeMap<&str, &str>,
    route_slots: &BTreeMap<String, graph::RouteSlot>,
    flags: ServeFlags,
) -> Result<Value, CandidateError> {
    let ServeFlags {
        environment_stdin,
        automatic_dependency_slots,
        report_started,
        returned_at_started,
        restart_in_place,
    } = flags;
    #[cfg(not(target_os = "macos"))]
    let _ = restart_in_place;
    #[cfg(target_os = "macos")]
    let configure = if matches!(action, "serve" | "serve-restore") {
        use hack_runtime_core::timings::{self, Step};
        timings::start(Step::GraphOwnerConfigure, None)
    } else {
        None
    };
    let report = hack_runtime_core::project::plan_normalized(candidate, options.compose)?;
    if report.plan_id != options.run.expected_plan {
        return Err(CandidateError::new(
            "stale_plan",
            "Normalized graph requires its current reviewed plan ID.",
        ));
    }
    if action == "source-compatibility" {
        if environment_stdin
            || !route_slots.is_empty()
            || options.run.live_source
            || options.run.shared_source
            || options.run.source_revision.is_some()
            || !options.run.readiness.is_empty()
            || singles.contains_key("--expect-generation")
            || singles.contains_key("--timeout-seconds")
        {
            return Err(CandidateError::new(
                "graph_arguments",
                "Source compatibility accepts only a reviewed normalized selection and run ID.",
            ));
        }
        return graph::source_compatibility(
            candidate,
            options.run.run_id,
            &report.plan_id,
            &report.plan,
            &graph::NormalizedInputIdentity {
                namespace: report.plan.namespace.clone(),
                original_compose_sha256: options.compose.expected_compose_sha256.into(),
                normalized_compose_sha256: report.plan.compose_sha256.clone(),
            },
        );
    }
    let encode = |receipt| {
        serde_json::to_value(receipt)
            .map_err(|_| CandidateError::new("graph_output", "Cannot encode graph receipt."))
    };
    if action == "run" {
        graph::compile_normalized_inputs(candidate, &options, &BTreeMap::new())?;
        return encode(graph::run_normalized(
            candidate,
            options,
            &BTreeMap::new(),
            Instant::now() + Duration::from_secs(120),
        )?);
    }
    #[cfg(target_os = "macos")]
    {
        use super::invalid;
        use std::{
            os::fd::{FromRawFd, OwnedFd},
            path::Path,
        };
        let generation = if action == "serve-restore" {
            let expected = singles
                .get("--expect-generation")
                .copied()
                .ok_or_else(invalid)?;
            if expected.len() != 64
                || !expected
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(invalid());
            }
            let selected = graph::foreground::restore_selection(candidate, options.run.run_id)?;
            if selected["generation"] != expected
                || selected["normalized_input"]["namespace"] != report.plan.namespace
            {
                return Err(invalid());
            }
            if selected["plan"] != options.run.expected_plan
                || selected["normalized_input"]["original_compose_sha256"]
                    != options.compose.expected_compose_sha256
                || selected["normalized_input"]["normalized_compose_sha256"]
                    != report.plan.compose_sha256
            {
                graph::source_compatibility(
                    candidate,
                    options.run.run_id,
                    &report.plan_id,
                    &report.plan,
                    &graph::NormalizedInputIdentity {
                        namespace: report.plan.namespace.clone(),
                        original_compose_sha256: options.compose.expected_compose_sha256.into(),
                        normalized_compose_sha256: report.plan.compose_sha256.clone(),
                    },
                )?;
            }
            Some(expected)
        } else {
            None
        };
        let managed = if environment_stdin {
            // SAFETY: validity is checked before transferring this explicitly requested stdin descriptor.
            if unsafe { libc::fcntl(0, libc::F_GETFD) } < 0 {
                return Err(invalid());
            }
            // SAFETY: the receiver takes ownership once and validates descriptor type, bounds and EOF.
            Some(super::environment::receive(
                unsafe { OwnedFd::from_raw_fd(0) },
                options.run.expected_plan,
                options.run.run_id,
            )?)
        } else {
            None
        };
        if action == "extend" {
            if options.run.live_source || !options.run.release_initializer_cache.is_empty() {
                return Err(invalid());
            }
            let generation = singles
                .get("--expect-generation")
                .copied()
                .ok_or_else(invalid)?;
            let cancel_wait = append_cancel_wait(
                singles.get("--cancel-wait-ms").copied(),
                options.run.readiness.len(),
            )?;
            let combined = match (
                singles.get("--combined-plan"),
                singles.get("--combined-normalized-sha256"),
                singles.get("--combined-normalized-file"),
            ) {
                (None, None, None) => None,
                (Some(plan), Some(normalized), Some(file)) => {
                    let bytes = crate::normalized_cli::load_file(file)?;
                    Some(graph::foreground::CombinedExtensionInput::new(
                        plan, normalized, &bytes,
                    )?)
                }
                _ => return Err(invalid()),
            };
            return graph::foreground::extend_request(
                candidate,
                options,
                generation,
                combined,
                route_slots,
                managed.as_ref(),
                cancel_wait,
                restart_in_place,
            );
        }
        let empty = BTreeMap::new();
        let no_files = graph::ManagedFiles::new();
        let values = managed.as_ref().map_or(&empty, |managed| managed.values());
        let files = managed
            .as_ref()
            .map_or(&no_files, |managed| managed.files());
        let inputs = graph::compile_normalized_inputs(candidate, &options, values)?;
        if let Some(managed) = &managed {
            managed.remaining()?;
        }
        let mut runtime = super::relay::runtime(
            candidate,
            Path::new(singles.get("--dependencies").copied().ok_or_else(invalid)?),
            options.run.expected_plan,
            singles
                .get("--expect-dependencies")
                .copied()
                .ok_or_else(invalid)?,
            &inputs.executable,
            super::relay::RunScope {
                id: options.run.run_id,
                automatic_slots: automatic_dependency_slots,
                expected_boot: singles.get("--expect-boot").copied(),
            },
        )?;
        runtime.report_started(report_started);
        runtime.returned_at_started(returned_at_started);
        let deadline = managed.as_ref().map_or_else(
            || Instant::now() + Duration::from_secs(120),
            |managed| managed.deadline(),
        );
        super::finish_owner_input(configure);
        if let Some(generation) = generation {
            encode(
                graph::foreground::serve_restore_normalized_with_routes_compiled(
                    candidate,
                    options,
                    inputs,
                    runtime,
                    graph::ManagedInput { values, files },
                    deadline,
                    route_slots,
                    generation,
                )?,
            )
        } else {
            encode(graph::foreground::serve_normalized_with_routes_compiled(
                candidate,
                options,
                inputs,
                runtime,
                graph::ManagedInput { values, files },
                deadline,
                route_slots,
            )?)
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (
            singles,
            route_slots,
            environment_stdin,
            automatic_dependency_slots,
            report_started,
            returned_at_started,
        );
        Err(CandidateError::new(
            "unsupported_host",
            "Normalized foreground graph requires macOS.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_reply_uses_the_frontends_serial_stop_budget() {
        // Two ten-second stops, 40 seconds to notice cancellation, and five for cleanup.
        assert_eq!(
            append_cancel_wait(Some("65000"), 2).unwrap(),
            Duration::from_secs(65)
        );
        assert_eq!(
            append_cancel_wait(Some("47000"), 1).unwrap(),
            Duration::from_secs(47)
        );
        assert_eq!(
            append_cancel_wait(Some("1005000"), 32).unwrap(),
            Duration::from_secs(1005)
        );
        assert_eq!(
            append_cancel_wait(None, 2).unwrap(),
            Duration::from_secs(105)
        );
        for invalid in ["0", "44999", "105001", "forever"] {
            assert_eq!(
                append_cancel_wait(Some(invalid), 2).unwrap_err().code,
                "graph_arguments"
            );
        }
    }
}
