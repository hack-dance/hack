//! Explicit tagged native source reaches the owning runtime without Compose normalization.
use super::*;
use hack_runtime_core::provider::graph::native;
use std::{
    os::fd::{FromRawFd, OwnedFd},
    time::Instant,
};

fn refused() -> CandidateError {
    CandidateError::new(
        "native_graph_arguments",
        "Use graph native plan --source-file FILE, run|serve --source-file FILE --expect-review SHA [--environment-stdin] [--timeout-seconds 1..300] [--storage-witness-tool FILE --expect-storage-witness-tool SHA], inspect|cleanup|recovery-selection|boot --run-id ID, recover-live-owner --run-id ID --expect-receipt SHA --expect-owner SHA, or logs --run-id ID --service SERVICE [--tail 1..1000], exec|one-off --run-id ID --service SERVICE [--workdir DIR] -- CMD..., or control --run-id ID --action status|cleanup; optional --json. Foreground ownership and its recovery require macOS. Native source and private envelopes require their exact kind/version; values omitted.",
    )
}
fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(super) fn command(candidate: &Candidate, args: &[&str]) -> Result<Value, CandidateError> {
    let (action, args) = args.split_first().ok_or_else(refused)?;
    if ["exec", "one-off"].contains(action) {
        return command_argv(candidate, args, *action == "one-off");
    }
    let mut singles = BTreeMap::new();
    let mut private = false;
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        match args[index] {
            "--json" if !json => {
                json = true;
                index += 1;
            }
            "--environment-stdin" if !private => {
                private = true;
                index += 1;
            }
            key @ ("--source-file"
            | "--expect-review"
            | "--timeout-seconds"
            | "--run-id"
            | "--action"
            | "--expect-receipt"
            | "--expect-owner"
            | "--service"
            | "--tail"
            | "--storage-witness-tool"
            | "--expect-storage-witness-tool") => {
                let value = *args
                    .get(index + 1)
                    .filter(|value| !value.starts_with("--"))
                    .ok_or_else(refused)?;
                if singles.insert(key, value).is_some() {
                    return Err(refused());
                }
                index += 2;
            }
            _ => return Err(refused()),
        }
    }
    if *action == "logs" {
        if private
            || !(2..=3).contains(&singles.len())
            || singles
                .keys()
                .any(|key| !["--run-id", "--service", "--tail"].contains(key))
        {
            return Err(refused());
        }
        let run = *singles
            .get("--run-id")
            .filter(|run| hex(run, 32))
            .ok_or_else(refused)?;
        let service = *singles
            .get("--service")
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 128
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            })
            .ok_or_else(refused)?;
        let raw = singles.get("--tail").copied().unwrap_or("200");
        let tail = raw.parse::<u16>().map_err(|_| refused())?;
        if !(1..=1000).contains(&tail) || tail.to_string() != raw {
            return Err(refused());
        }
        #[cfg(target_os = "macos")]
        {
            return native::foreground::logs(candidate, run, service, tail);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, service, tail);
            return Err(foreground_unavailable());
        }
    }
    if *action == "recover-live-owner" {
        if private || singles.len() != 3 {
            return Err(refused());
        }
        let run = *singles
            .get("--run-id")
            .filter(|run| hex(run, 32))
            .ok_or_else(refused)?;
        let receipt = *singles
            .get("--expect-receipt")
            .filter(|receipt| hex(receipt, 64))
            .ok_or_else(refused)?;
        let owner = *singles
            .get("--expect-owner")
            .filter(|owner| hex(owner, 64))
            .ok_or_else(refused)?;
        #[cfg(target_os = "macos")]
        {
            return serde_json::to_value(native::foreground::recovery::recover(
                candidate,
                native::foreground::recovery::Options {
                    run,
                    expect_receipt: receipt,
                    expect_owner: owner,
                },
            )?)
            .map_err(|_| refused());
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, receipt, owner);
            return Err(foreground_unavailable());
        }
    }
    if *action == "boot" {
        // Read-only and lock-free (HACK-2715): which pool boot a run's receipt belongs to,
        // and whether the cleanup from an ended boot admits it. It needs no running pool.
        if private || singles.len() != 1 {
            return Err(refused());
        }
        let run = *singles
            .get("--run-id")
            .filter(|run| hex(run, 32))
            .ok_or_else(refused)?;
        return serde_json::to_value(native::boot_check(candidate, run)?).map_err(|_| refused());
    }
    if *action == "recovery-selection" {
        if private || singles.len() != 1 {
            return Err(refused());
        }
        let run = *singles
            .get("--run-id")
            .filter(|run| hex(run, 32))
            .ok_or_else(refused)?;
        #[cfg(target_os = "macos")]
        {
            return serde_json::to_value(native::foreground::recovery::select(candidate, run)?)
                .map_err(|_| refused());
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = run;
            return Err(foreground_unavailable());
        }
    }
    if *action == "control" {
        if private || singles.len() != 2 {
            return Err(refused());
        }
        let run = *singles
            .get("--run-id")
            .filter(|run| hex(run, 32))
            .ok_or_else(refused)?;
        let action = match singles.get("--action").copied() {
            Some("status") => "status",
            Some("observe") => "observe",
            Some("cleanup") => "cleanup",
            _ => return Err(refused()),
        };
        #[cfg(target_os = "macos")]
        {
            use hack_runtime_core::provider::graph::native::foreground::{Action, RequestOptions};
            return native::foreground::request(
                candidate,
                RequestOptions {
                    run,
                    action: if action == "status" {
                        Action::Status
                    } else if action == "observe" {
                        Action::Observe
                    } else {
                        Action::Cleanup
                    },
                },
            );
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (run, action);
            return Err(foreground_unavailable());
        }
    }
    if ["inspect", "cleanup"].contains(action) {
        if private || singles.len() != 1 {
            return Err(refused());
        }
        let run = *singles
            .get("--run-id")
            .filter(|run| hex(run, 32))
            .ok_or_else(refused)?;
        return if *action == "inspect" {
            serde_json::to_value(native::inspect(candidate, run)?).map_err(|_| refused())
        } else {
            serde_json::to_value(native::cleanup(candidate, run)?).map_err(|_| refused())
        };
    }
    if !["plan", "run", "serve", "frontend-plan", "frontend-serve"].contains(action)
        || singles.contains_key("--run-id")
        || singles.contains_key("--action")
        || singles.contains_key("--expect-receipt")
        || singles.contains_key("--expect-owner")
        || singles.contains_key("--service")
        || singles.contains_key("--tail")
    {
        return Err(refused());
    }
    let path = Path::new(singles.get("--source-file").ok_or_else(refused)?);
    let timeout = singles
        .get("--timeout-seconds")
        .map(|value| value.parse::<u64>().map_err(|_| refused()))
        .transpose()?
        .unwrap_or(30);
    if !(1..=300).contains(&timeout)
        || (["plan", "frontend-plan"].contains(action)
            && (private
                || singles.contains_key("--expect-review")
                || singles.contains_key("--storage-witness-tool")
                || singles.contains_key("--expect-storage-witness-tool")
                || singles.contains_key("--timeout-seconds")))
    {
        return Err(refused());
    }
    let storage_tool = match (
        singles.get("--storage-witness-tool"),
        singles.get("--expect-storage-witness-tool"),
    ) {
        (None, None) => None,
        (Some(path), Some(digest)) if Path::new(path).is_absolute() && hex(digest, 64) => {
            Some(native::StorageTool::read(Path::new(path), digest)?)
        }
        _ => return Err(refused()),
    };
    #[cfg(not(target_os = "macos"))]
    if ["serve", "frontend-serve"].contains(action) {
        return Err(foreground_unavailable());
    }
    let started = Instant::now();
    let mut deadline = started
        .checked_add(Duration::from_secs(timeout))
        .ok_or_else(refused)?;
    let source = if ["frontend-plan", "frontend-serve"].contains(action) {
        native::selection::Source::read_frontend(path, *action == "frontend-serve")?
    } else {
        native::selection::Source::read(path)?
    };
    if ["plan", "frontend-plan"].contains(action) {
        return serde_json::to_value(source.select(candidate, deadline)?.review())
            .map_err(|_| refused());
    }
    let expected = *singles
        .get("--expect-review")
        .filter(|review| hex(review, 64))
        .ok_or_else(refused)?;
    let run = source.run_id().to_owned();
    let mut selected = source.select(candidate, deadline)?;
    if selected.review().review_id() != expected {
        return Err(CandidateError::new(
            "native_graph_review_changed",
            "Native authored selection or public environment policy changed; no provider work was started.",
        ));
    }
    let managed = if private {
        // SAFETY: duplicate checked stdin into an owned descriptor; the bounded private receiver
        // verifies its type, deadline, EOF and schema. The original process descriptor stays owned.
        let fd = unsafe { libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3) };
        if fd < 0 {
            return Err(refused());
        }
        let managed = hack_runtime_core::provider::managed_environment::receive_native(
            unsafe { OwnedFd::from_raw_fd(fd) },
            expected,
            &run,
        )?;
        deadline = deadline.min(managed.deadline());
        Some(managed)
    } else {
        None
    };
    selected.restrict_deadline(deadline)?;
    let empty = BTreeMap::new();
    let prepared = selected.prepare(
        candidate,
        managed.as_ref().map_or(&empty, |managed| managed.values()),
    )?;
    drop(managed);
    if storage_tool.is_some() && prepared.input().inputs().storage.is_empty() {
        return Err(refused());
    }
    #[cfg(target_os = "macos")]
    if ["serve", "frontend-serve"].contains(action) {
        return serde_json::to_value(native::foreground::serve_with_storage_tool(
            candidate,
            prepared,
            storage_tool.as_ref(),
            if *action == "serve" {
                native::foreground::FrontendLoss::Stop
            } else {
                native::foreground::FrontendLoss::Ignore
            },
        )?)
        .map_err(|_| refused());
    }
    // HACK-2908: only a serving owner publishes a route and supervises its
    // publisher. `run` returns at ready with no owner, so it never admits one.
    if prepared.input().inputs().route.is_some() {
        return Err(CandidateError::new(
            "native_graph_route_owner",
            "A routed native-format run needs a serving owner that publishes its route; use graph native serve. Nothing was started.",
        ));
    }
    serde_json::to_value(native::run_with_storage_tool(
        candidate,
        prepared,
        storage_tool.as_ref(),
    )?)
    .map_err(|_| refused())
}

#[cfg(not(target_os = "macos"))]
fn foreground_unavailable() -> CandidateError {
    CandidateError::new(
        "native_graph_foreground_unsupported",
        "Native foreground ownership requires the supported macOS provider; no private descriptor or provider was used.",
    )
}

/// One parsed `exec` or `one-off` request. `expect_review` is present exactly when
/// an exec reads its service's fresh values from private stdin (HACK-2944).
#[derive(Debug, PartialEq, Eq)]
struct ArgvRequest<'a> {
    run: &'a str,
    service: &'a str,
    workdir: Option<&'a str>,
    argv: Vec<String>,
    expect_review: Option<&'a str>,
}

/// Close the argument domain before any stdin, pin or owner read. Fresh values
/// (`--environment-stdin`) are an exec's only, and bind to `--expect-review`.
fn parse_argv<'a>(args: &[&'a str], one_off: bool) -> Result<ArgvRequest<'a>, CandidateError> {
    let split = args.iter().position(|s| *s == "--").ok_or_else(refused)?;
    let (options, command) = args.split_at(split);
    let mut values = BTreeMap::new();
    let mut json = false;
    let mut environment = false;
    let mut i = 0;
    while i < options.len() {
        if options[i] == "--json" && !json {
            json = true;
            i += 1;
            continue;
        }
        if options[i] == "--environment-stdin" && !environment && !one_off {
            environment = true;
            i += 1;
            continue;
        }
        if !["--run-id", "--service", "--workdir"].contains(&options[i])
            && !(options[i] == "--expect-review" && !one_off)
        {
            return Err(refused());
        }
        let value = *options.get(i + 1).ok_or_else(refused)?;
        if values.insert(options[i], value).is_some() {
            return Err(refused());
        }
        i += 2;
    }
    let run = *values
        .get("--run-id")
        .filter(|v| hex(v, 32))
        .ok_or_else(refused)?;
    let service = *values.get("--service").ok_or_else(refused)?;
    let argv = command[1..]
        .iter()
        .map(|s| (*s).to_owned())
        .collect::<Vec<_>>();
    let workdir = values.get("--workdir").copied();
    let expect_review = values.get("--expect-review").copied();
    // The shared wire validator closes argv, service and cwd before any owner read.
    if service.is_empty()
        || service.len() > 128
        || !service
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        || argv.is_empty()
        || argv.len() > 256
        || argv[0].is_empty()
        || argv.iter().any(|s| s.contains('\0') || s.len() > 16 * 1024)
        || argv.iter().map(String::len).sum::<usize>() > 64 * 1024
        || workdir.is_some_and(|p| !p.starts_with('/') || p.contains('\0') || p.len() > 4096)
        || environment != expect_review.is_some()
        || expect_review.is_some_and(|review| !hex(review, 64))
    {
        return Err(refused());
    }
    Ok(ArgvRequest {
        run,
        service,
        workdir,
        argv,
        expect_review,
    })
}

/// `exec` runs inside the live member; `one-off` runs the same closed argv domain in
/// a fresh container that the owner creates from the member and reaps afterwards.
/// An exec with `--environment-stdin` reads one bounded private envelope from stdin,
/// as the Compose-format `graph exec` does, and forwards only that service's values.
fn command_argv(
    candidate: &Candidate,
    args: &[&str],
    one_off: bool,
) -> Result<Value, CandidateError> {
    let request = parse_argv(args, one_off)?;
    #[cfg(target_os = "macos")]
    {
        let ArgvRequest {
            run,
            service,
            workdir,
            argv,
            expect_review,
        } = request;
        if one_off {
            return native::foreground::one_off(candidate, run, service, &argv, workdir);
        }
        let managed = expect_review
            .map(|review| {
                // SAFETY: duplicate checked stdin into an owned descriptor; the bounded
                // private receiver verifies its type, deadline, EOF and schema.
                let fd = unsafe { libc::fcntl(0, libc::F_DUPFD_CLOEXEC, 3) };
                if fd < 0 {
                    return Err(refused());
                }
                hack_runtime_core::provider::managed_environment::receive(
                    unsafe { OwnedFd::from_raw_fd(fd) },
                    review,
                    run,
                )
                .map(|managed| (review, managed))
            })
            .transpose()?;
        native::foreground::exec(
            candidate,
            run,
            service,
            &argv,
            workdir,
            managed.as_ref().map(|(review, managed)| (*review, managed)),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        // No private descriptor is read where no owner can run.
        let _ = (candidate, request, one_off);
        Err(foreground_unavailable())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const RUN: &str = "11111111111111111111111111111111";

    #[test]
    fn exec_reads_fresh_values_only_with_an_exact_review_binding() {
        let review = "a".repeat(64);
        let base = ["--run-id", RUN, "--service", "web"];
        let with = |extra: &[&'static str], tail: &[&'static str]| {
            let mut args: Vec<&str> = base.to_vec();
            args.extend_from_slice(extra);
            args.push("--");
            args.extend_from_slice(tail);
            args
        };
        let mut fresh = base.to_vec();
        fresh.extend([
            "--expect-review",
            &review,
            "--environment-stdin",
            "--json",
            "--",
        ]);
        fresh.extend(["printenv", "$TOKEN; literal"]);
        let parsed = parse_argv(&fresh, false).unwrap();
        assert_eq!(parsed.expect_review, Some(review.as_str()));
        assert_eq!(parsed.argv, ["printenv", "$TOKEN; literal"]);
        assert_eq!(parsed.service, "web");
        // Without values, unchanged: no review pin is read or required.
        let plain = parse_argv(&with(&["--json"], &["true"]), false).unwrap();
        assert_eq!(plain.expect_review, None);
        // Each half alone, a repeated flag, a short review, or any of it on a one-off refuses.
        let mut stdin_only = base.to_vec();
        stdin_only.extend(["--environment-stdin", "--", "true"]);
        assert!(parse_argv(&stdin_only, false).is_err());
        let mut review_only = base.to_vec();
        review_only.extend(["--expect-review", &review, "--", "true"]);
        assert!(parse_argv(&review_only, false).is_err());
        let mut twice = fresh.clone();
        twice.insert(4, "--environment-stdin");
        assert!(parse_argv(&twice, false).is_err());
        let short = "a".repeat(63);
        let mut bad = base.to_vec();
        bad.extend([
            "--expect-review",
            &short,
            "--environment-stdin",
            "--",
            "true",
        ]);
        assert!(parse_argv(&bad, false).is_err());
        assert!(parse_argv(&fresh, true).is_err());
        assert!(parse_argv(&stdin_only, true).is_err());
        assert!(parse_argv(&with(&["--json"], &["true"]), true).is_ok());
        // Flags after the separator stay literal argv, never options.
        let literal = parse_argv(&with(&[], &["--environment-stdin"]), false).unwrap();
        assert_eq!(literal.argv, ["--environment-stdin"]);
        assert_eq!(literal.expect_review, None);
    }
}
