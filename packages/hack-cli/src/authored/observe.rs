//! Resolve read-only status and finite logs before contacting the owner.
//! Once the read starts, all outcomes belong to this invocation.
use super::*;

pub(super) fn live(
    cmd: &Invocation,
    request: Request,
    mut session: Session,
    timing: timings::Finite,
    invoke: impl FnOnce(&Request, &Candidate, &str) -> Result<Value, CandidateError> + Send + 'static,
) -> Option<io::Result<ExitCode>> {
    let source = status::source(cmd, &session.project)?;
    let saved = &mut session.saved;
    let receipt = saved.receipt.as_ref()?;
    // Hook owners still supply their lifecycle metadata. Resolve all
    // optional address inputs before sending an observation.
    let frontend = match &request {
        Request::Status => {
            if absent(&saved.prefix.with_extension("live-stop.json")) {
                if !saved.detached || !absent(&saved.prefix.with_extension("hooks.json")) {
                    return None;
                }
                None
            } else {
                Some(saved.live_stop()?.frontend)
            }
        }
        Request::Logs { service, .. } => {
            receipt.resources().get(&format!("container:{service}"))?;
            None
        }
    };
    let signals = match QuitSignals::listen() {
        Ok(signals) => signals,
        Err(error) => return Some(Err(error)),
    };
    let address = if request == Request::Status {
        let result = address::Address::select(
            cmd,
            &session.project,
            &session.candidate.checkout,
            saved.receipt.as_ref()?,
            &signals.status,
        );
        if let Some(code) = interrupted_exit(&signals.status) {
            return Some(Ok(code));
        }
        result?
    } else {
        None
    };
    Some(observe(
        cmd,
        request,
        session,
        ObservationPlan {
            source,
            frontend,
            address,
            signals,
        },
        timing,
        invoke,
    ))
}

struct ObservationPlan {
    source: Option<Authored>,
    frontend: Option<crate::saved::Frontend>,
    address: Option<address::Address>,
    signals: QuitSignals,
}

// Status and finite logs are bounded reads. The owner transport has its own
// longer budget. Return at the frontend deadline even if it is still draining.
// This function owns process exit. No worker holds a terminal or writes output.
fn observe(
    cmd: &Invocation,
    request: Request,
    session: Session,
    plan: ObservationPlan,
    mut timing: timings::Finite,
    invoke: impl FnOnce(&Request, &Candidate, &str) -> Result<Value, CandidateError> + Send + 'static,
) -> io::Result<ExitCode> {
    let Session {
        candidate,
        project,
        saved,
        binary,
    } = session;
    let ObservationPlan {
        source,
        frontend,
        address,
        signals: status,
    } = plan;
    let home = candidate.checkout.clone();
    let failure = |timing: timings::Finite| {
        timing.finish(Some(&status.status), true, || {
            request.failure(cmd.flag("json"))
        })
    };
    let Some(ready) = &saved.receipt else {
        return failure(timing);
    };
    let Some(run) = &saved.run else {
        return failure(timing);
    };
    let path = candidate.executable.clone();
    let check = || {
        binary.check(&path)?;
        saved.check()?;
        project.unchanged().then_some(())?;
        binary.check(&path)
    };
    if check().is_none() {
        return failure(timing);
    }
    let operation = request.clone();
    let target = run.clone();
    let result = timing.request(|| {
        bounded_read(&status.status, Duration::from_secs(15), move || {
            invoke(&operation, &candidate, &target)
        })
    });
    let Some(result) = result else {
        return interrupted_exit(&status.status).map_or_else(|| failure(timing), Ok);
    };
    if check().is_none() {
        return failure(timing);
    }
    if let Some(code) = interrupted_exit(&status.status) {
        return Ok(code);
    }
    let report = interpreted(&request, run, ready, result);
    match report {
        Some(Report::Status(mut observed)) => {
            if observed.status == "observed"
                && frontend.is_some_and(|owner| owner.lost(&status.status))
            {
                observed.frontend = Some("lost");
            }
            if observed.status == "observed"
                && let Some(address) = address
                && interrupted_exit(&status.status).is_none()
            {
                let current = address::Address::select(cmd, &project, &home, ready, &status.status);
                address.attach(&mut observed, current.flatten());
            }
            let summary = observed.supplement(cmd, &project, source.as_ref(), &status.status);
            if let Some(code) = interrupted_exit(&status.status) {
                return Ok(code);
            }
            if summary.is_none() || check().is_none() {
                return failure(timing);
            }
            timing.finish(Some(&status.status), false, || {
                Report::Status(observed).print(cmd)
            })
        }
        Some(report) => timing.finish(Some(&status.status), false, || report.print(cmd)),
        None => failure(timing),
    }
}

pub(super) fn interpreted(
    request: &Request,
    run: &str,
    ready: &Receipt,
    result: Result<Value, CandidateError>,
) -> Option<Report> {
    match result {
        Ok(value) => parsed(request, run, ready, value),
        Err(error) => {
            let code = if error.code == "native_graph_foreground" {
                error.cause_code.as_deref().unwrap_or_default()
            } else {
                error.code
            };
            match (request, code) {
                (Request::Status, "graph_status_changed") => Some(Report::Status(Status::empty(
                    "runtime_busy",
                    Some(run.to_owned()),
                ))),
                (Request::Status, "runtime_not_running") => Some(Report::Status(Status::empty(
                    "runtime_not_running",
                    Some(run.to_owned()),
                ))),
                (Request::Logs { .. }, "runtime_not_running") => Some(Report::Stopped),
                _ => None,
            }
        }
    }
}
