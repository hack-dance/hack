//! Serve takes one framed request, starts a session of its own and detaches
//! its pipes after the ready frame. Add is a short-lived client. A broken
//! reply from either operation is never a reason to send the launch again.
use super::*;
use crate::process;
use protocol::{Launch, Process};
use std::{io::Write, process::Stdio};
use zeroize::Zeroize;

fn serve(
    file: &Path,
    request: Zeroizing<Vec<u8>>,
    token: &str,
    signal: &AtomicUsize,
) -> Option<Receipt> {
    let mut child = command(file, "serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let result = (|| {
        let mut input = child.stdin.take()?;
        let mut output = child.stdout.take()?;
        let receipt: Receipt =
            process::bounded_read(signal, Duration::from_secs(40), move || {
                input.write_all(&request).ok()?;
                drop(input);
                drop(request);
                protocol::read_within(&mut output, Duration::from_secs(40)).ok()
            })??;
        checked(&receipt, token)?;
        (receipt.supervisor_pid == child.id() && receipt.outcome == "ready").then_some(receipt)
    })();
    if result.is_none() {
        process::terminate(&child);
    }
    // A foreground CLI can outlive a short command. Reap it without
    // waiting for the lifetime of an independent, healthy owner.
    let _ = std::thread::Builder::new()
        .name("lifecycle-wait".into())
        .spawn(move || {
            let _ = child.wait();
        });
    result
}

pub(in crate::compose) fn preflight(signal: &AtomicUsize) -> Option<()> {
    matching(&binary()?, signal)
}

pub(in crate::compose) fn launch(
    dir: &Path,
    entry: &Value,
    process: Process,
    log_path: &Path,
    serve_new: bool,
    signal: &AtomicUsize,
    current: impl Fn() -> Option<()>,
) -> Option<Receipt> {
    let token = entry["ownershipToken"].as_str()?;
    let root = root(dir, entry)?;
    protocol::validate_control(1, &root, token).ok()?;
    process.validate().ok()?;
    let name = process.name.clone();
    let display = process.display_name.clone()?;
    let owner = Directory::hold(&root, true)?;
    let file = binary()?;
    matching(&file, signal)?;
    let mut launch = Launch {
        version: 1,
        root,
        owner_token: token.into(),
        processes: vec![process],
        log_path: Some(log_path.to_owned()),
    };
    let request = frame(&launch);
    for process in &mut launch.processes {
        for value in process.env.values_mut() {
            value.zeroize();
        }
    }
    drop(launch);
    let request = request?;
    let check = || {
        current()?;
        owner.check()?;
        (signal.load(Ordering::Relaxed) == 0).then_some(())
    };
    check()?;
    let receipt = if serve_new {
        serve(&file, request, token, signal)?
    } else {
        let result = Task::capture_bounded(
            &mut command(&file, "add"),
            &request,
            signal,
            Duration::from_secs(40),
            protocol::LIMIT + 4,
            4096,
        )
        .ok()?;
        if !result.status.success() {
            return None;
        }
        reply(&result.stdout, token)?
    };
    check()?;
    (receipt.outcome == "ready"
        && receipt.supervisor_pid > 1
        && receipt.reason.is_none()
        && receipt.unknown_process_names.is_empty()
        && receipt
            .processes
            .iter()
            .any(|state| state.name == name && state.display_name.as_ref() == Some(&display)))
    .then_some(receipt)
}
