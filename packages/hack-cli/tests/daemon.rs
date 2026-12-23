#[path = "daemon/api.rs"]
mod api;
mod common;
#[path = "common/pty.rs"]
mod pty;

use common::Fixture;
use std::{
    fs,
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn setup() -> Fixture {
    let f = Fixture::new();
    f.script(
        "hack-cli-compat",
        "echo transfer >> \"$HOME/transfers\"; exit 42",
    );
    f
}

fn logs(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.args(["daemon", "logs"]);
    cmd
}

fn log(home: PathBuf, bytes: impl AsRef<[u8]>) {
    let dir = home.join("daemon");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("hackd.log"), bytes).unwrap();
}

#[test]
fn absent_or_empty_logs_warn_without_starting_or_creating_a_daemon() {
    let f = setup();
    let home = f.path.join(".hack");
    for missing in [true, false] {
        if !missing {
            log(home.clone(), "");
        }
        let out = logs(&f).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(out.stderr, b"WARN: No hackd logs found yet\n");
        assert!(out.stdout.is_empty());
        if missing {
            assert!(!home.join("daemon").exists());
        } else {
            assert_eq!(fs::read_dir(home.join("daemon")).unwrap().count(), 1);
        }
    }
    log(home, "\n \t \r\n\u{feff}\n\u{a0}");
    let out = logs(&f).output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty());
    assert_eq!(out.stdout, b"\n");
}

#[test]
fn tail_counts_nonblank_records_and_preserves_their_contents() {
    let f = setup();
    let header = (0..201).map(|n| format!("line {n}\n")).collect::<String>();
    let retained = " first \r\n\u{85}\n  final  \n";
    let mut data =
        format!("\u{feff}{header} first \r\n\u{85}\n  \n\u{feff}\n  final  ").into_bytes();
    let all = format!("{header}{retained}");
    log(f.path.join(".hack"), &data);
    for (args, expected) in [
        (&[][..], &all["line 0\nline 1\nline 2\nline 3\n".len()..]),
        (
            &["--tail"],
            &all["line 0\nline 1\nline 2\nline 3\n".len()..],
        ),
        (&["--tail", "0"], &all),
        (&["--tail=0.5"], &all),
        (&["--tail=-4"], &all),
        (&["--tail=3e0"], retained),
        (&["--tail", "0x2"], "\u{85}\n  final  \n"),
        (&["--tail", "1.8"], "  final  \n"),
        (
            &["--tail=bad"],
            &all["line 0\nline 1\nline 2\nline 3\n".len()..],
        ),
    ] {
        let out = logs(&f).args(args).output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{args:?}");
        assert_eq!(out.stdout, expected.as_bytes(), "{args:?}");
    }
    data.extend_from_slice(b"\n\x80end");
    log(f.path.join(".hack"), &data);
    let out = logs(&f).args(["--tail", "1"]).output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty());
    assert_eq!(out.stdout, "\u{fffd}end\n".as_bytes());
}

#[test]
fn invalid_separate_tail_values_reach_usage_handling_before_log_output() {
    let f = setup();
    log(f.path.join(".hack"), "never print this line");
    for args in [
        &["--tail", "bad"][..],
        &["--tail", "Infinity"],
        &["--tail", "NaN"],
        &["--tail", "0xzz"],
        &["--tail", "0x+1"],
        &["--tail", "bad", "--tail", "1"],
    ] {
        let out = logs(&f).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.starts_with(b"hack daemon logs "));
        assert!(!String::from_utf8_lossy(&out.stdout).contains("never print this line"));
        assert_eq!(out.stderr,b"ERROR: Unexpected arguments: 1 more than this command accepts. They are not shown because they may contain values.\n");
    }
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn active_home_is_independent_of_config_and_conflicts_fail_before_output() {
    let f = setup();
    let ordinary = f.path.join("ordinary");
    let candidate = f.path.join("candidate");
    log(f.path.join(".hack"), "other");
    log(ordinary.clone(), "ordinary");
    log(candidate.clone(), "candidate");
    let mut cmd = logs(&f);
    cmd.env("HACK_HOME", &ordinary).env(
        "HACK_GLOBAL_CONFIG_PATH",
        f.path.join(".hack/hack.config.json"),
    );
    let out = cmd.output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty());
    assert_eq!(out.stdout, b"ordinary\n");
    cmd.env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_ENTRYPOINT", &f.binary)
        .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
        .env("HACK_CANDIDATE_CLI_HOME", &candidate)
        .env(
            "HACK_CANDIDATE_NATIVE_HOME",
            candidate.join("native-runtime"),
        );
    let out = cmd.output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty());
    assert_eq!(out.stdout, b"candidate\n");
    let out = cmd
        .env("HACK_NATIVE_HOME", ordinary.join("native-runtime"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(out.stderr.starts_with(
        b"ERROR: E_CONFIG_INVALID: hack-next requires its receipt-owned native home."
    ));
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn legacy_files_defer_before_writing() {
    let f = setup();
    for bytes in [vec![0xff, 0xfe, 65, 0], vec![b'x'; 5 * 1024 * 1024 + 1]] {
        log(f.path.join(".hack"), bytes);
        let out = logs(&f).output().unwrap();
        assert_eq!(out.status.code(), Some(42));
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
    }
    assert_eq!(
        fs::read(f.path.join("transfers")).unwrap(),
        b"transfer\ntransfer\n"
    );
}

#[test]
fn a_stalled_reader_does_not_delay_cancellation_or_trigger_replay() {
    let f = setup();
    log(f.path.join(".hack"), vec![b'x'; 5 * 1024 * 1024]);
    let mut child = logs(&f)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 1];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut first)
        .unwrap();
    assert_eq!(&first, b"x");
    // SAFETY: this test still owns the unreaped child.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("blocked log output prevented cancellation");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(143));
    assert!(out.stderr.is_empty());
    assert!(!f.path.join("transfers").exists());
}
