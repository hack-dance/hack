//! Batch reads are single-use. All fixtures use private local plaintext.
use super::{Fixture, compose, report, wait_for_read};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Child, Output, Stdio},
    time::{Duration, Instant},
};

fn finish(mut child: Child) -> Output {
    let by = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= by {
            let _ = child.kill();
            child.wait().unwrap();
            panic!("hydration stalled after a single producer closed");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

fn fifo(f: &Fixture, binary: &Path) -> (Child, File) {
    let path = f.path.join("input.pipe");
    let mut child = f
        .command_at(binary)
        .args(["env", "hydrate", "--file", "input.pipe", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Do not depend on a sleep for rendezvous. Only a waiting reader can
    // admit this nonblocking writer.
    let by = Instant::now() + Duration::from_secs(15);
    loop {
        match OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
        {
            Ok(writer) => return (child, writer),
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) && Instant::now() < by => {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "exited before FIFO open"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("could not connect the fixture producer: {e}");
            }
        }
    }
}

fn fixture() -> Fixture {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let name =
        std::ffi::CString::new(f.path.join("input.pipe").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: the path is a live nul-terminated string under the private fixture.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    f
}

#[test]
fn hydrate_fifo_waits_for_eof_and_never_reopens_on_error_or_late_edit() {
    let f = fixture();
    let path = f.path.join(".hack/hack.env.local.yaml");
    for bytes in [b"".as_slice(), b"PIPE=canary\nPIPE=duplicate\n"] {
        let (child, mut tx) = fifo(&f, &f.binary);
        tx.write_all(bytes).unwrap();
        drop(tx);
        let status = report(finish(child), 1);
        assert!(!status.to_string().contains("canary"));
        assert!(!path.exists());
    }
    let (child, mut tx) = fifo(&f, &f.binary);
    tx.write_all(b"PIPE=canary\n").unwrap();
    assert!(!path.exists());
    fs::write(&path, super::ALTERNATE_LAYOUTS[0]).unwrap();
    drop(tx);
    let status = report(finish(child), 1);
    assert!(!status.to_string().contains("canary"));
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        super::ALTERNATE_LAYOUTS[0]
    );
}

#[test]
fn hydrate_descriptor_pipe_cancels_during_input_without_publication_or_replay() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let (rx, mut tx) = std::io::pipe().unwrap();
    tx.write_all(b"PIPE=canary\n").unwrap();
    let mut child = f
        .cmd()
        .args(["env", "hydrate", "--file", "/dev/fd/0", "--json"])
        .stdin(Stdio::from(rx.try_clone().unwrap()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    wait_for_read(rx, &mut child);
    // SAFETY: this unreaped child still owns its process ID.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    let out = finish(child);
    assert_eq!(out.status.code(), Some(143));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    assert!(!f.path.join(".hack/hack.env.local.yaml").exists());
    drop(tx);
}

#[test]
fn hydrate_bounded_descriptor_handles_early_eof_and_oversized_input() {
    let f = compose();
    f.script("hack-cli-compat", "exit 81");
    let path = f.path.join(".hack/hack.env.local.yaml");
    let spawn = |rx: std::io::PipeReader| {
        f.cmd()
            .args(["env", "hydrate", "--file", "/dev/fd/0", "--json"])
            .stdin(Stdio::from(rx))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let (rx, mut tx) = std::io::pipe().unwrap();
    let child = spawn(rx);
    let sender = std::thread::spawn(move || {
        tx.write_all(b"PIPE=canary").unwrap();
        tx.write_all(&vec![b'x'; 1048577 - b"PIPE=canary".len()])
            .unwrap();
    });
    let status = report(finish(child), 1);
    sender.join().unwrap();
    assert!(status.to_string().contains("1048576-byte limit"));
    assert!(!status.to_string().contains("canary"));
    assert!(!path.exists());

    // Process substitution can finish even before the child starts.
    let (rx, mut tx) = std::io::pipe().unwrap();
    tx.write_all(b"PIPE=sample").unwrap();
    drop(tx);
    let status = report(finish(spawn(rx)), 0);
    assert_eq!(status["added"], serde_json::json!(["PIPE"]));
    assert!(fs::read_to_string(path).unwrap().contains("sample"));
}

fn imported(f: &Fixture, binary: &Path) -> (serde_json::Value, Vec<u8>, u32) {
    let (child, mut tx) = fifo(f, binary);
    tx.write_all(b"COLOR=blue\nOTHER=canary").unwrap();
    drop(tx);
    let status = report(finish(child), 0);
    assert!(!status.to_string().contains("canary"));
    let path = f.path.join(".hack/hack.env.local.yaml");
    (
        status,
        fs::read(&path).unwrap(),
        fs::metadata(&path).unwrap().mode(),
    )
}

#[test]
fn hydrate_named_pipe_delivers_once_in_a_standalone_installation() {
    let f = fixture();
    let (report, bytes, mode) = imported(&f, &f.binary);
    assert_eq!(report["added"], serde_json::json!(["COLOR", "OTHER"]));
    assert!(bytes.windows(6).any(|v| v == b"canary"));
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn compare_hydrate_named_pipe_with_reference() {
    let f = fixture();
    let reference = std::path::PathBuf::from(std::env::var_os("HACK_CLI_REFERENCE").unwrap());
    let rust = imported(&f, &f.binary);
    fs::remove_file(f.path.join(".hack/hack.env.local.yaml")).unwrap();
    let ts = imported(&f, &reference);
    assert!(
        rust == ts,
        "hydration result, local mapping or permissions differ"
    );
}
