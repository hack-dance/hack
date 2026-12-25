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

fn utf16le(text: &str) -> Vec<u8> {
    [0xff, 0xfe]
        .into_iter()
        .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
        .collect()
}

#[test]
fn legacy_log_markers_and_incomplete_code_units_match_the_installed_reader() {
    let f = setup();
    let home = f.path.join(".hack");
    for (bytes, expected) in [
        (utf16le("older\n  \nβ 😍\r\n"), "β 😍\r\n"),
        (vec![0xff, 0xfe, 65, 0, 66], "A\n"),
        (vec![0xff, 0xfe, 0, 0xd8], "�\n"),
        (vec![0xfe, 0xff, 0, 65], "��\0A\n"),
        (vec![0xff, 0xfe], "��\n"),
    ] {
        log(home.clone(), bytes);
        let out = logs(&f).args(["--tail", "1"]).output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        assert_eq!(out.stdout, expected.as_bytes());
    }
    log(home, [0xff, 0xfe, 65]);
    let empty = logs(&f).output().unwrap();
    assert_eq!(empty.status.code(), Some(1));
    assert!(empty.stdout.is_empty());
    assert_eq!(empty.stderr, b"WARN: No hackd logs found yet\n");
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn large_log_windows_must_cover_every_requested_nonblank_line() {
    let f = setup();
    let home = f.path.join(".hack");
    for wide in [false, true] {
        let mut data = if wide {
            utf16le(&"x".repeat(3 * 1024 * 1024))
        } else {
            vec![b'x'; 6 * 1024 * 1024]
        };
        let end = "\nα\r\n \t\n  last  ";
        if wide {
            data.extend_from_slice(&utf16le(end)[2..]);
            data.push(0xff);
        } else {
            data.extend_from_slice(end.as_bytes());
            // The first byte picked up by the last 5 MiB is a continuation byte.
            let start = data.len() - 5 * 1024 * 1024;
            data[start - 1..start + 1].copy_from_slice("α".as_bytes());
        }
        log(home.clone(), data);
        let out = logs(&f).args(["--tail", "2"]).output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty());
        assert_eq!(out.stdout, "α\r\n  last  \n".as_bytes());
        for n in ["3", "0"] {
            let out = logs(&f).args(["--tail", n]).output().unwrap();
            assert_eq!(out.status.code(), Some(42));
            assert!(out.stdout.is_empty() && out.stderr.is_empty());
        }
    }
    assert_eq!(
        fs::read(f.path.join("transfers")).unwrap(),
        b"transfer\n".repeat(4)
    );
}

#[test]
fn a_single_line_larger_than_the_window_defers_before_writing() {
    let f = setup();
    log(f.path.join(".hack"), vec![b'x'; 5 * 1024 * 1024 + 1]);
    let out = logs(&f).output().unwrap();
    assert_eq!(out.status.code(), Some(42));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    assert_eq!(fs::read(f.path.join("transfers")).unwrap(), b"transfer\n");
}

#[test]
fn log_pipe_at_a_terminal_handles_non_unicode_color_settings_without_a_companion() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let f = Fixture::new();
    let mut cmd = f.cmd();
    cmd.env("NO_COLOR", OsStr::from_bytes(b"\xff"))
        .arg("log-pipe");
    let mut tty = pty::Pty::spawn(&mut cmd);
    tty.expect_exit(1);
    assert!(tty.sent("No stdin detected. Pipe logs into this command."));
    assert!(!tty.sent("\x1b["));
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
