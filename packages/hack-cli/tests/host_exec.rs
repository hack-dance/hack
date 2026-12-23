//! Run the actual CLI with private projects and synthetic child programs.
//! These tests have no controlling terminal, even when Cargo has one.
mod common;
use common::Fixture;
use serde_json::Value;
use std::{
    fs,
    io::{self, Write},
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn project() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "services:\n  web:\n    image: example/web\n",
    )
    .unwrap();
    fs::write(f.path.join(".hack/hack.env.default.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    EXAMPLE: global\n    HACK_GATEWAY_TOKEN: SYNTHETIC\n  web:\n    EXAMPLE: selected\n").unwrap();
    f.script("hack-cli-compat", "echo handoff >> transfers; exit 42");
    f
}

fn exec(f: &Fixture, family: &str) -> Command {
    let mut c = f.cmd();
    c.env("HACK_HOME", f.path.join("state"))
        .env("HACK_ENV_SECRET_KEY", "SYNTHETIC")
        .args([family, "exec"])
        .stdin(Stdio::null());
    // SAFETY: setsid is async-signal-safe, and touches only this new child.
    unsafe {
        c.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    c
}

fn receipt(f: &Fixture) -> Value {
    let dir = f.path.join("state/host-commands");
    assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    let paths = fs::read_dir(dir)
        .unwrap()
        .map(|p| p.unwrap().path())
        .filter(|p| p.extension().is_some_and(|s| s == "json"))
        .collect::<Vec<_>>();
    assert_eq!(paths.len(), 1);
    assert_eq!(
        paths[0].metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    let text = fs::read_to_string(&paths[0]).unwrap();
    assert!(!text.contains("CANARY") && !text.contains("SYNTHETIC") && !text.contains("EXAMPLE"));
    serde_json::from_str(&text).unwrap()
}

fn wait_for(path: &Path) {
    let until = Instant::now() + Duration::from_secs(8);
    while !path.exists() {
        assert!(
            Instant::now() < until,
            "missing {}",
            path.file_name().unwrap().to_string_lossy()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn send(child: &Child, signal: i32) {
    // SAFETY: this test holds the unreaped wrapper, never a receipt PID.
    assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
}

#[test]
fn literal_arguments_pipes_environment_and_usage_are_observed_once() {
    for family in ["host", "env"] {
        let f = project();
        f.script(
            "fixture",
            r#"
test "$PWD" = "$HOME"
test "$EXAMPLE" = selected
test -z "${HACK_ENV_SECRET_KEY+x}${HACK_GATEWAY_TOKEN+x}"
printf '%s\n' "$@"
cat
echo diagnostic >&2
echo ran >> starts
exit 23"#,
        );
        let mut run = exec(&f, family)
            .args([
                "--service",
                "web",
                "--",
                "fixture",
                "two words",
                "",
                "--json",
                "--timeout",
                "ARG-CANARY",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let wrapper = run.id();
        run.stdin.take().unwrap().write_all(b"incoming\n").unwrap();
        let out = run.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(23), "{out:?}");
        assert_eq!(
            out.stdout,
            b"two words\n\n--json\n--timeout\nARG-CANARY\nincoming\n"
        );
        assert_eq!(out.stderr, b"diagnostic\n");
        assert_eq!(fs::read(f.path.join("starts")).unwrap(), b"ran\n");
        assert!(!f.path.join("transfers").exists());
        let row = receipt(&f);
        assert_eq!(row["project"], "dashboard");
        assert_eq!(row["projectRoot"], f.path.to_str().unwrap());
        assert_eq!(row["executable"], "fixture");
        assert_eq!(row["wrapper"]["pid"], wrapper);
        assert_eq!(row["child"]["pid"], row["processGroupId"]);
        assert_eq!(row["ownsProcessGroup"], true);
        assert_eq!(row["lifetime"], "command");
        assert!(row["timeoutMs"].is_null());
        assert_eq!(row["status"], "exited");
        assert_eq!(row["exitCode"], 23);
        assert!(row["finishedAt"].is_string());
        assert!(row["cpuTimeMs"].as_f64().is_some_and(|v| v >= 0.));
        assert!(row["maxRssBytes"].as_u64().is_some());
    }
}

#[test]
fn shell_expands_inside_the_child_and_keeps_the_command_out_of_diagnostics() {
    let f = project();
    let out = exec(&f, "host")
        .args([
            "--scope",
            "web",
            "--lifetime",
            "persistent",
            "--shell",
            r#"  printf '%s' "$EXAMPLE-CANARY"; exit 9  "#,
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(9), "{out:?}");
    assert_eq!(out.stdout, b"selected-CANARY");
    let row = receipt(&f);
    assert_eq!(row["lifetime"], "persistent");
    assert_eq!(row["executable"], "sh");
    assert_eq!(row["exitCode"], 9);
}

#[test]
fn an_unusable_receipt_directory_cannot_change_execution_or_write_through_an_alias() {
    let f = project();
    let state = f.path.join("state");
    fs::create_dir(&state).unwrap();
    let other = f.path.join("other");
    fs::create_dir(&other).unwrap();
    symlink(&other, state.join("host-commands")).unwrap();
    let out = exec(&f, "env")
        .args(["--", "/bin/sh", "-c", "echo once; exit 31"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(31), "{out:?}");
    assert_eq!(out.stdout, b"once\n");
    assert_eq!(
        out.stderr,
        b"hack: host-command diagnostics unavailable; execution continues.\n"
    );
    assert!(fs::read_dir(&other).unwrap().next().is_none());
}

#[test]
fn timeout_finishes_the_group_even_if_the_leader_exits_early() {
    let f = project();
    f.script(
        "stubborn",
        r#"
trap 'exit 7' TERM
( trap '' TERM; echo here > ready; /bin/sleep 5; echo escaped > escaped ) &
wait"#,
    );
    // Budget for a cold shell to start its descendant before timeout.
    // The descendant keeps stdout open until after the timeout and grace.
    let out = exec(&f, "host")
        .args(["--timeout", "2.4", "--", "stubborn"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(124), "{out:?}");
    assert!(f.path.join("ready").exists());
    // The descendant inherited captured stdout. A surviving child would
    // have kept output() open through the write above.
    assert!(!f.path.join("escaped").exists());
    let row = receipt(&f);
    assert_eq!(row["lifetime"], "bounded");
    assert_eq!(row["timeoutMs"], 2400);
    assert_eq!(row["status"], "timed_out");
    assert_eq!(row["exitCode"], 124);
}

#[test]
fn first_cancellation_owns_exit_status_and_a_second_one_escalates() {
    for (signal, escalation) in [
        (libc::SIGINT, libc::SIGTERM),
        (libc::SIGTERM, libc::SIGINT),
        (libc::SIGTERM, libc::SIGTERM),
    ] {
        let f = project();
        f.script(
            "stubborn",
            r#"
trap 'echo seen > signalled' INT TERM
echo ready > ready
n=0
while test "$n" -lt 160; do n=$((n+1)); /bin/sleep 0.05; done"#,
        );
        let mut child = exec(&f, "env").args(["--", "stubborn"]).spawn().unwrap();
        wait_for(&f.path.join("ready"));
        send(&child, signal);
        wait_for(&f.path.join("signalled"));
        let started = Instant::now();
        send(&child, escalation);
        assert_eq!(child.wait().unwrap().code(), Some(128 + signal));
        assert!(started.elapsed() < Duration::from_millis(1750));
        let row = receipt(&f);
        assert_eq!(row["status"], "cancelled");
        assert_eq!(row["exitCode"], 128 + signal);
    }
}

#[test]
fn a_failed_preflight_never_spawns_or_records_a_command() {
    let f = project();
    f.script("run-me", "echo unexpected > unexpected");
    for args in [
        &["--", "unavailable-fixture"][..],
        &["--timeout", "1", "--lifetime", "persistent", "--", "run-me"],
        &["--target", "unsupported", "--", "run-me"],
        &["--shell", "run-me", "--", "run-me"],
    ] {
        let out = exec(&f, "host").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{args:?} {out:?}");
    }
    assert!(!f.path.join("unexpected").exists());
    assert!(!f.path.join("state").exists());
}

#[test]
fn path_search_skips_empty_entries_and_resolves_relative_to_the_project() {
    let f = project();
    fs::create_dir(f.path.join("tools")).unwrap();
    f.script("which-one", "echo wrong");
    fs::create_dir(f.path.join("earlier")).unwrap();
    let earlier = f.path.join("earlier/which-one");
    fs::write(&earlier, "#!/bin/sh\necho wrong\n").unwrap();
    fs::set_permissions(&earlier, fs::Permissions::from_mode(0o644)).unwrap();
    f.script("tools/which-one", "echo from-project");
    fs::write(f.path.join(".hack/hack.env.default.yaml"),
      "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    PATH: 'missing::earlier:tools'\n").unwrap();
    let out = exec(&f, "host")
        .current_dir(f.path.parent().unwrap())
        .arg("--path")
        .arg(&f.path)
        .args(["--", "which-one"])
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"from-project\n", "{out:?}");
    assert_eq!(receipt(&f)["executable"], "which-one");
}

#[test]
fn a_plain_executable_is_never_interpreted_as_an_implicit_shell() {
    let f = project();
    let path = f.path.join("unrecognized");
    fs::write(&path, "echo unexpected > ran\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    let out = exec(&f, "env")
        .args(["--", "./unrecognized", "CANARY"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stderr).contains("CANARY"));
    for file in ["ran", "transfers", "state"] {
        assert!(!f.path.join(file).exists());
    }
}

#[test]
fn a_stubborn_child_is_reaped_after_the_grace_period() {
    let f = project();
    f.script(
        "resist",
        "trap '' TERM INT\necho ready > ready\nexec /bin/sleep 8",
    );
    let mut child = exec(&f, "host").args(["--", "resist"]).spawn().unwrap();
    wait_for(&f.path.join("ready"));
    let start = Instant::now();
    send(&child, libc::SIGTERM);
    assert_eq!(child.wait().unwrap().code(), Some(143));
    assert!(start.elapsed() >= Duration::from_millis(1900));
    assert!(start.elapsed() < Duration::from_secs(6));
    assert_eq!(receipt(&f)["status"], "cancelled");
}

#[test]
fn inspection_of_a_persistent_orphan_never_signals_or_restarts_it() {
    let f = project();
    f.script(
        "persist",
        r#"
echo run >> starts
n=0
while ! test -f finish && test "$n" -lt 500; do n=$((n+1)); /bin/sleep 0.03; done
echo finished > done"#,
    );
    let mut child = exec(&f, "host")
        .args(["--lifetime", "persistent", "--", "persist", "CANARY"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&f.path.join("starts"));
    let dir = f.path.join("state/host-commands");
    let end = Instant::now() + Duration::from_secs(8);
    while !fs::read_dir(&dir)
        .is_ok_and(|mut d| d.any(|p| p.unwrap().path().extension().is_some_and(|s| s == "json")))
    {
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let out = f
        .cmd()
        .env("HACK_HOME", f.path.join("state"))
        .args(["host", "ps", "--json"])
        .output()
        .unwrap();
    // A file, not a saved PID, asks this private program to finish.
    fs::write(f.path.join("finish"), b"").unwrap();
    wait_for(&f.path.join("done"));
    assert!(out.status.success(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    let row = &doc["commands"][0];
    assert_eq!(row["status"], "orphaned");
    assert_eq!(row["attention"], "persistent_wrapper_lost");
    assert_eq!(row["ownership"], "pid_and_start_time");
    assert_eq!(receipt(&f)["status"], "running");
    assert_eq!(fs::read(f.path.join("starts")).unwrap(), b"run\n");
}
