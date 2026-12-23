mod common;
use common::Fixture;
use serde_json::Value;
use std::{fs, os::unix::fs::symlink, process::Command};

fn control(f: &Fixture, command: &str) -> Command {
    let mut cmd = f.cmd();
    cmd.args(["daemon", command])
        .env("HACK_SYSTEMD_DISABLE", "1")
        .env("HACK_LAUNCHD_DISABLE", "1");
    cmd
}
fn setup() -> Fixture {
    let f = Fixture::new();
    f.script(
        "hack-cli-compat",
        "echo transfer >> \"$HOME/transfers\"; exit 42",
    );
    f.script("systemctl", "exit 27");
    fs::create_dir(f.path.join(".hack/daemon")).unwrap();
    f
}
#[test]
fn stop_no_pid_and_clear_live_pid_do_not_transfer() {
    let f = setup();
    let output = control(&f, "stop").arg("--json").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["data"]["schema"], "hack.daemon-stop.v1");
    assert_eq!(doc["data"]["action"], "none");
    assert_eq!(doc["data"]["manager"], "none");
    assert_eq!(doc["data"]["daemon"]["running"], false);
    let file = f.path.join(".hack/daemon/hackd.pid");
    fs::write(&file, std::process::id().to_string()).unwrap();
    let out = control(&f, "clear").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("stop it before clearing"));
    assert!(file.exists() && !f.path.join("transfers").exists());
}
#[test]
fn refuse_linked_or_nonempty_socket_names_and_malformed_records() {
    let f = setup();
    let dir = f.path.join(".hack/daemon");
    let file = dir.join("hackd.pid");
    let socket = dir.join("hackd.sock");
    fs::write(&file, "9007199254740991\n").unwrap();
    symlink(&file, &socket).unwrap();
    for cmd in ["stop", "clear"] {
        assert_eq!(control(&f, cmd).output().unwrap().status.code(), Some(1));
        assert!(socket.is_symlink() && file.exists());
    }
    fs::remove_file(&socket).unwrap();
    fs::write(&socket, "unrelated").unwrap();
    assert_eq!(
        control(&f, "clear").output().unwrap().status.code(),
        Some(1)
    );
    assert_eq!(fs::read(&socket).unwrap(), b"unrelated");
    fs::remove_file(&socket).unwrap();
    fs::write(&file, "1234 notes\n").unwrap();
    assert_eq!(
        control(&f, "clear").output().unwrap().status.code(),
        Some(1)
    );
    assert_eq!(fs::read(&file).unwrap(), b"1234 notes\n");
    assert!(!f.path.join("transfers").exists());
}
#[cfg(target_os = "linux")]
#[test]
fn stale_files_removed_only_after_socket_closes() {
    let f = setup();
    let dir = f.path.join(".hack/daemon");
    let file = dir.join("hackd.pid");
    let socket = dir.join("hackd.sock");
    fs::write(&file, "9007199254740991\n").unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    for cmd in ["stop", "clear"] {
        let out = control(&f, cmd).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(socket.exists() && file.exists());
    }
    drop(listener);
    let out = control(&f, "clear").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!socket.exists() && !file.exists());
    fs::write(&file, "9007199254740991").unwrap();
    fs::write(&socket, "").unwrap();
    assert!(control(&f, "stop").output().unwrap().status.success());
    assert!(!socket.exists() && !file.exists() && !f.path.join("transfers").exists());
}

#[test]
fn candidate_uses_no_service_and_cannot_launch_without_its_own_bundle() {
    let f = setup();
    let file = f.path.join(".hack/daemon/hackd.pid");
    fs::write(&file, "9007199254740991").unwrap();
    for action in ["start", "restart", "install"] {
        let out = control(&f, action)
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_RUNTIME_BACKEND", "compose")
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "E_DAEMON_SERVICE");
        let why = doc["error"]["message"].as_str().unwrap();
        assert!(
            why.contains(if action == "install" {
                "login service"
            } else {
                "no executable hack-v5"
            }),
            "{why}"
        );
        assert!(file.exists());
    }
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn service_install_declines_disabled_and_isolated_homes_before_querying_the_manager() {
    let f = setup();
    for cmd in [control(&f, "install"), {
        let mut cmd = f.cmd();
        cmd.args(["daemon", "install"])
            .env("HACK_HOME", f.path.join("second"));
        cmd
    }] {
        let mut cmd = cmd;
        let out = cmd.arg("--json").output().unwrap();
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(doc["error"]["code"], "E_PERMISSION");
        assert!(matches!(
            doc["error"]["detail"]["reason"].as_str(),
            Some("disabled" | "isolated-hack-home")
        ));
    }
    assert!(!f.path.join("transfers").exists());
}

#[path = "common/pty.rs"]
mod pty;

fn preview(f: &Fixture) -> pty::Pty {
    let mut cmd = f.cmd();
    cmd.args(["doctor", "--fix", "--only", "install-leftovers"])
        .env("HACK_SYSTEMD_DISABLE", "1")
        .env("HACK_LAUNCHD_DISABLE", "1");
    let mut session = pty::Pty::spawn(&mut cmd);
    session.until(|s| s.sent("Apply this repair?") && s.sent("[y/N]"));
    assert!(session.sent("Preview: clear stale PID/socket entries"));
    session
}

#[test]
fn install_repair_confirms_once_and_never_expands_to_newer_state() {
    let f = setup();
    let root = f.path.join(".hack/daemon");
    let pid = root.join("hackd.pid");
    let socket = root.join("hackd.sock");
    let private = root.join("hackd.internal.sock");
    fs::write(&pid, b"2147483647\n").unwrap();
    fs::write(&socket, b"").unwrap();
    fs::write(&private, b"").unwrap();
    for input in [b"\r", b"\x03", b"n"] {
        let mut session = preview(&f);
        session.send(input);
        session.expect_exit(0);
        assert!(pid.is_file() && socket.is_file());
    }
    for path in [&pid, &socket] {
        let mut session = preview(&f);
        let newer = root.join("new");
        fs::write(&newer, fs::read(path).unwrap()).unwrap();
        fs::rename(newer, path).unwrap();
        session.send(b"y");
        session.expect_exit(1);
        assert!(session.sent("cleanup stopped"));
        assert!(pid.is_file() && socket.is_file());
    }
    let mut session = preview(&f);
    session.send(b"y");
    session.expect_exit(0);
    assert!(session.sent("Cleared stale hackd state."));
    assert!(!pid.exists() && !socket.exists());
    assert!(private.exists());
    assert!(!f.path.join("transfers").exists());
}

#[test]
fn install_checks_do_not_exec_a_shadowing_binary_or_a_manager() {
    let f = setup();
    fs::create_dir(f.path.join("front")).unwrap();
    f.script("front/hack", "touch ran");
    f.script("systemctl", "touch ran");
    let out = f
        .cmd()
        .args(["doctor", "--install-checks", "--json"])
        .env(
            "PATH",
            format!(
                "{}/front:{}:/usr/bin:/bin",
                f.path.display(),
                f.path.display()
            ),
        )
        .env("HACK_SYSTEMD_DISABLE", "1")
        .env("HACK_LAUNCHD_DISABLE", "1")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let checks = doc["data"]["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 7);
    assert_eq!(checks[0]["id"], "install-path");
    assert_eq!(checks[0]["status"], "warn");
    assert!(
        checks[0]["detail"]
            .as_str()
            .unwrap()
            .contains("~/front/hack")
    );
    assert!(checks.iter().all(|v| v["durationMs"] == 0));
    assert!(!f.path.join("ran").exists() && !f.path.join("transfers").exists());
}
