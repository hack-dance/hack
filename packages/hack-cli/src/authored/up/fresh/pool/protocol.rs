use super::*;
use crate::authored::tests::Store;
use serde_json::json;
use std::io::Read;
use std::{os::unix::process::ExitStatusExt, process::Output};

fn by() -> Instant {
    Instant::now() + Duration::from_secs(1)
}

fn boot() -> Output {
    Output {
        status: std::process::ExitStatus::from_raw(2 << 8),
        stdout: Vec::new(),
        stderr: serde_json::to_vec(&json!({
            "message":"discard this diagnostic",
            "code":"admission_rejected",
            "admission":{"version":1,"reasons":[{"kind":"load"}]}
        }))
        .unwrap(),
    }
}

fn rejection() -> native::admission::Refused {
    request_result(&["runtime", "up", "--json"].map(str::to_owned), &boot())
        .unwrap()
        .unwrap_err()
}

#[test]
fn the_same_failure_on_recover_or_during_image_selection_is_ambiguous() {
    for action in ["recover", "ensure-image", "status"] {
        assert!(
            request_result(&["runtime", action, "--json"].map(str::to_owned), &boot()).is_none()
        );
    }
    assert!(
        !String::from_utf8(rejection().encode().unwrap())
            .unwrap()
            .contains("discard")
    );
}

#[test]
fn a_confirmed_refusal_requires_boot_and_relinquishes_admission_first() {
    for (prefix, expected) in [
        ("SC", vec![CREATE]),
        ("SB", vec![BOOT]),
        ("SBE", vec![BOOT, RECOVER]),
    ] {
        let f = Store::new();
        let held = f.fresh_admission().unwrap();
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        writer.write_all(prefix.as_bytes()).unwrap();
        assert!(f.fresh_admission().is_none());
        refused(&mut writer, held, rejection()).unwrap();
        drop(writer);
        f.fresh_admission().unwrap().release().unwrap();
        let mut seen = Vec::new();
        let result = progress(&mut reader, by(), &AtomicUsize::new(0), 1, |s| {
            seen.push(s.to_owned());
            Some(())
        })
        .unwrap()
        .unwrap_err();
        assert_eq!(seen, expected);
        assert_eq!(
            result.detail()["admission"]["reasons"],
            json!([{"kind":"load"}])
        );
        assert_eq!(reader.read(&mut [0]).unwrap(), 0);
        assert!(!f.record.exists());
    }
}

#[test]
fn never_write_a_refusal_while_a_reserved_start_is_pending() {
    let f = Store::new();
    let mut held = f.fresh_admission().unwrap();
    let signal = AtomicUsize::new(0);
    let path = held.source(b"{}", &signal).unwrap();
    let ready: Receipt = serde_json::from_value(f.wire["record"]["receipt"].clone()).unwrap();
    held.reserve(ready.review(), &signal).unwrap();
    let (mut writer, mut reader) = UnixStream::pair().unwrap();
    assert!(refused(&mut writer, held, rejection()).is_none());
    drop(writer);
    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
    assert!(path.is_file());
    assert!(f.fresh_admission().is_none());
}

fn exchange(prefix: &str, data: &[u8], length: usize) -> (UnixStream, UnixStream) {
    let (mut writer, reader) = UnixStream::pair().unwrap();
    writer.write_all(prefix.as_bytes()).unwrap();
    writer.write_all(&(length as u32).to_be_bytes()).unwrap();
    writer.write_all(data).unwrap();
    (writer, reader)
}

#[test]
fn premature_repeated_post_image_or_corrupt_reports_are_not_refusals() {
    let valid = rejection().encode().unwrap();
    let rejected = |(writer, mut reader): (UnixStream, UnixStream)| {
        drop(writer);
        assert!(progress(&mut reader, by(), &AtomicUsize::new(0), 1, |_| Some(())).is_none());
    };
    for prefix in [
        "F", "SF", "SIF", "SCIF", "SBIF", "SBIEF", "SICF", "SEF", "SCEF", "SCBF", "SBCF", "SBEEF",
        "SBFQ", "SB",
    ] {
        rejected(exchange(prefix, &valid, valid.len()));
    }
    for invalid in [
        b"".as_slice(),
        b"nul",
        b"null null",
        br#"{"message":"discard"}"#,
        br#"{"version":1,"reasons":[{"kind":"host","kind":"load"}]}"#,
    ] {
        rejected(exchange("SBF", invalid, invalid.len()));
    }
    rejected(exchange("SCF", &valid, valid.len() + 1));
    rejected(exchange("SCF", &[], native::admission::LIMIT + 1));
}

#[test]
fn cancellation_or_a_broken_progress_sink_takes_precedence_over_a_buffered_refusal() {
    let valid = rejection().encode().unwrap();
    for cancel in [true, false] {
        let (_writer, mut reader) = exchange("SCF", &valid, valid.len());
        let signal = AtomicUsize::new(0);
        assert!(
            progress(&mut reader, by(), &signal, 1, |_| {
                if cancel {
                    signal.store(libc::SIGINT as usize, std::sync::atomic::Ordering::Relaxed);
                    Some(())
                } else {
                    None
                }
            })
            .is_none()
        );
    }
}

#[test]
fn success_requires_the_same_worker_to_exit_cleanly_with_no_extra_bytes_or_inherited_writer() {
    // A concurrent fork can hold a copy of the socket until exec. Create
    // the pair in a fresh process so only this test can keep a writer open.
    const CHILD: &str = "HACK_TEST_REFUSAL_SOCKET";
    if std::env::var_os(CHILD).is_none() {
        const TEST: &str = concat!(
            "authored::up::fresh::pool::protocol::",
            "success_requires_the_same_worker_to_exit_cleanly_with_no_extra_bytes_or_inherited_writer",
        );
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--test-threads=1"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            stdout.contains("test result: ok. 1 passed; 0 failed;"),
            "{stdout}"
        );
        return;
    }
    for (script, open, signal, confirmed) in [
        ("exit 0", false, 0, true),
        ("exit 1", false, 0, false),
        ("printf F >&0", false, 0, false),
        ("exit 0", true, 0, false),
        ("kill -STOP $$", false, libc::SIGTERM, false),
    ] {
        let (peer, worker) = UnixStream::pair().unwrap();
        let _also_held = open.then(|| worker.try_clone().unwrap());
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", script])
            .stdin(Stdio::from(OwnedFd::from(worker)))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        runtime::session(&mut command);
        let child = command.spawn().unwrap();
        drop(command);
        let started = Instant::now();
        assert_eq!(
            confirm_refusal(child, peer, &AtomicUsize::new(signal as usize)).is_some(),
            confirmed,
            "script={script:?} open={open} signal={signal} elapsed={:?}",
            started.elapsed()
        );
    }
}
