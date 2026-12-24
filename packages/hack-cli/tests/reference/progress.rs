use super::{Fixture, Value, fs, json, setup};
use std::{
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const DRIVER: &str = r#"
case "$1" in
  info) echo fixture-daemon;;
  compose)
    case " $* " in
      *" version "*) echo 2.36.2;;
      *" ps "*)
        if test ! -e "$HOME/down"; then
          printf '{"ID":"a1","Service":"web","Name":"orchard-web-1","Project":"orchard","State":"running","Status":"Up","ExitCode":0,"Labels":{"com.docker.compose.project.working_dir":"%s/.hack"}}\n' "$HOME"
          printf '{"ID":"a2","Service":"migrate","Name":"orchard-migrate-1","Project":"orchard","State":"exited","Status":"Exited (0)","ExitCode":0,"Labels":{"com.docker.compose.project.working_dir":"%s/.hack"}}\n' "$HOME"
        fi;;
      *" down "*) echo down >> "$HOME/effects"; touch "$HOME/down";;
      *" up "*)
        echo up >> "$HOME/effects"
        if test -e "$HOME/fail"; then exit 3; fi
        if test -e "$HOME/block"; then
          touch "$HOME/creating"
          i=0
          while test ! -e "$HOME/release"; do
            i=$((i+1))
            test "$i" -lt 400 || exit 4
            sleep .025
          done
        fi;;
    esac;;
esac
exit 0
"#;

fn request(reference: bool, args: &[&str]) -> (Fixture, Command) {
    let (f, mut cmd) = setup(reference);
    f.script("docker", DRIVER);
    fs::write(f.path.join(".hack/docker-compose.yml"),
        "name: orchard\nservices:\n  web:\n    image: scratch\n  migrate:\n    image: scratch\n    restart: 'no'\n").unwrap();
    cmd.env("HACK_RUNTIME_BACKEND", "compose")
        .arg("--no-interactive")
        .args(args)
        .arg("--progress");
    (f, cmd)
}

fn parse(stdout: &[u8], action: &str) -> Vec<Value> {
    let raw = std::str::from_utf8(stdout).unwrap();
    assert!(raw.ends_with('\n'), "{raw:?}");
    assert!(raw.lines().last().unwrap().starts_with("{\"ok\":"), "{raw}");
    let mut lines: Vec<Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|_| panic!("{raw}")))
        .collect();
    assert!(lines.len() >= 2, "{raw}");
    let (last, events) = lines.split_last_mut().unwrap();
    for (i, event) in events.iter_mut().enumerate() {
        assert!(event.get("ok").is_none());
        let ts = event.as_object_mut().unwrap().remove("ts").unwrap();
        assert!(
            ts.as_str()
                .is_some_and(|t| t.len() == 24 && t.ends_with('Z'))
        );
        if i == 0 {
            assert_eq!(
                *event,
                json!({"schema":"hack.lifecycle-progress.v1","type":"start","action":action,"project":"orchard"})
            );
        } else {
            assert_eq!(event["type"], "progress");
            assert!(event.get("schema").is_none());
        }
    }
    assert!(last["ok"].is_boolean());
    if let Some(data) = last.get_mut("data").and_then(Value::as_object_mut) {
        assert!(data.remove("durationMs").unwrap().is_number());
    }
    lines
}

fn unknown(reference: bool, action: &str) -> Value {
    let (f, mut cmd) = request(reference, &[action, "absent"]);
    let out = cmd.arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(!f.path.join("effects").exists());
    if action == "up" {
        assert!(out.stdout.starts_with(b"{\n"), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    } else {
        let lines = parse(&out.stdout, action);
        assert_eq!(lines.len(), 2);
        lines.last().unwrap().clone()
    }
}

fn run(reference: bool, args: &[&str], fail: bool) -> Value {
    let (f, mut cmd) = request(reference, args);
    if fail {
        fs::write(f.path.join("fail"), "").unwrap();
    }
    let out = cmd.arg("--json").output().unwrap();
    assert_eq!(out.status.success(), !fail, "{args:?} {out:?}");
    let lines = parse(&out.stdout, args[0]);
    let effects = fs::read_to_string(f.path.join("effects")).unwrap();
    let expected = match (args[0], fail) {
        ("down", _) => "down\n",
        (_, true) => "up\n",
        _ => "up\nup\n",
    };
    assert_eq!(effects, expected);
    json!([
        lines,
        out.status.code(),
        String::from_utf8(out.stderr).unwrap()
    ])
}

#[test]
fn compose_progress_orders_observed_phases_and_closes_once() {
    for action in ["up", "down", "restart"] {
        let report = run(false, &[action], false);
        let lines = report[0].as_array().unwrap();
        let phases: Vec<_> = lines[1..lines.len() - 1]
            .iter()
            .map(|e| json!([e["service"], e["phase"]]))
            .collect();
        let mut expected = vec![];
        if action != "up" {
            expected.extend([json!([null, "stopping"]), json!([null, "stopped"])]);
        }
        if action == "down" {
            expected.push(json!(["web", "stopped"]));
        } else {
            expected.extend([
                json!([null, "images"]),
                json!([null, "starting"]),
                json!(["web", "running"]),
                json!(["migrate", "completed"]),
            ]);
        }
        assert_eq!(phases, expected, "{action}");
        assert_eq!(lines.last().unwrap()["ok"], true);
    }
    let failed = run(false, &["up"], true);
    assert_eq!(failed[0].as_array().unwrap().len(), 3);
    assert_eq!(failed[0][1]["phase"], "images");
    assert_eq!(failed[0][2]["error"]["code"], "E_COMPOSE_FAILED");
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn lifecycle_progress_matches_the_reference() {
    for args in [
        &["up"][..],
        &["down"],
        &["restart"],
        &["up", "web"],
        &["restart", "web"],
    ] {
        assert_eq!(run(false, args, false), run(true, args, false), "{args:?}");
    }
    assert_eq!(run(false, &["up"], true), run(true, &["up"], true));
    for action in ["up", "restart"] {
        assert_eq!(unknown(false, action), unknown(true, action));
    }
}

#[test]
fn progress_refusals_precede_the_stream() {
    for action in ["up", "restart"] {
        assert_eq!(unknown(false, action)["error"]["code"], "E_USAGE");
    }
    for action in ["up", "down", "restart"] {
        let (f, mut cmd) = request(false, &[action]);
        let text = cmd.output().unwrap();
        assert_eq!(text.status.code(), Some(1));
        assert!(text.stdout.is_empty());
        assert!(
            String::from_utf8(text.stderr)
                .unwrap()
                .contains("--progress requires --json.")
        );
        let out = cmd
            .arg("--json")
            .env("HACK_RUNTIME_BACKEND", "native")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.starts_with(b"{\n"));
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            json!({"ok":false,"error":{"code":"E_USAGE","message":"Native lifecycle commands do not support --progress yet."}})
        );
        assert!(!f.path.join("effects").exists());
    }
    let (f, mut cmd) = request(false, &["down", "--service", "web"]);
    let out = cmd.arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["message"],
        "down --service only stops a service on the local Compose backend."
    );
    assert!(!f.path.join("effects").exists());
}

fn cached(reference: bool, action: &str, mode: &str) -> (Fixture, Command) {
    cache_fixture(reference, action, mode, &["--progress", "--json"])
}

fn cache_fixture(reference: bool, action: &str, mode: &str, flags: &[&str]) -> (Fixture, Command) {
    let (f, mut cmd) = setup(reference);
    cmd.env("HACK_RUNTIME_BACKEND", "compose")
        .arg("--no-interactive")
        .arg(action)
        .args(flags);
    fs::write(f.path.join("mode"), mode).unwrap();
    fs::write(f.path.join("bun.lock"), "fixture-v1\n").unwrap();
    fs::write(f.path.join("package.json"), "{}\n").unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        r#"name: orchard
services:
  web:
    image: scratch
    depends_on:
      migrate: {condition: service_completed_successfully}
    volumes: [shared_data:/deps:ro]
  migrate:
    image: scratch
    restart: 'no'
    platform: linux/amd64
    entrypoint: []
    command: ["install-tool"]
    volumes: [shared_data:/deps]
    labels:
      hack.dependencies.cache-volume: shared_data
      hack.dependencies.cache-protocol: locked-v1
      hack.dependencies.cache-verify: '["verify-tool"]'
volumes:
  shared_data: {}
"#,
    )
    .unwrap();
    let protocol = r#"
mode=$(cat "$HOME/mode")
id=$(printf '%064d' 1)
old=$(printf '%064d' 2)
stamp=2099-01-01T00:00:00.123456789Z
wait_for() {
  i=0
  while ! test -f "$HOME/$1"; do
    i=$((i+1))
    test "$i" -le 150 || exit 43
    sleep .02
  done
}
event() {
  printf '{"Type":"container","Action":"start","Actor":{"ID":"%s","Attributes":{"com.docker.compose.project":"%s","com.docker.compose.service":"%s"}},"timeNano":%s}\n' "$1" "$2" "$3" "$4"
}
case "$1" in
  events)
    echo events >> "$HOME/probes"
    test "$mode" != unavailable || exit 1
    wait_for start-phase
    event "$id" another migrate 4102444800000000000
    event "$id" orchard web 4102444800000000000
    event "$id" orchard migrate 1
    event "invalid" orchard migrate 4102444800000000000
    event "$old" orchard migrate 4102444800000000000
    wait_for checked
    event "$id" orchard migrate 4102444800000000000
    exit 0;;
  inspect)
    case "$*" in
      *startedAt*)
        echo inspect >> "$HOME/probes"
        service=migrate
        case "$4" in
          "$old")
            case "$mode" in
              mismatch) service=web;;
              *) stamp=2001-01-01T00:00:00Z;;
            esac
            touch "$HOME/checked";;
          "$id")
            case "$mode" in
              duplicate) echo '{}'; touch "$HOME/published";;
              wrong-id) set -- inspect --format template "$old"; touch "$HOME/published";;
            esac;;
          *) exit 21;;
        esac
        printf '{"id":"%s","labels":{"com.docker.compose.project":"orchard","com.docker.compose.service":"%s"},"startedAt":"%s"}\n' "$4" "$service" "$stamp"
        exit 0;;
    esac;;
  logs)
    test "$*" = "logs --follow --since $stamp $id"
    echo logs >> "$HOME/probes"
    echo 'HACK_DEPENDENCY_PHASE_V1 failed' >&2
    echo 'untrusted installer output'
    echo 'HACK_DEPENDENCY_PHASE_V1 verifying extra'
    printf '%05000dHACK_DEPENDENCY_PHASE_V1 failed\n' 1
    printf 'HACK_DEPENDENCY_PHASE_V1 wait'
    printf 'ing\nHACK_DEPENDENCY_PHASE_V1 waiting\n'
    echo 'HACK_DEPENDENCY_PHASE_V1 installing'
    if test "$mode" = stalled; then
      echo "$$" > "$HOME/log-pid"
      touch "$HOME/published"
      exec sleep 30
    fi
    if test "$mode" = fast-failure || test "$mode" = cancel-drain; then
      touch "$HOME/published"
      wait_for compose-exited
      sleep .08
      if test "$mode" = cancel-drain; then
        echo "$$" > "$HOME/log-pid"
        exec sleep 30
      fi
      echo 'HACK_DEPENDENCY_PHASE_V1 failed'
      echo 'HACK_DEPENDENCY_PHASE_V1 failed'
      exit 0
    fi
    echo 'HACK_DEPENDENCY_PHASE_V1 ready'
    printf 'HACK_DEPENDENCY_PHASE_V1 verifying'
    touch "$HOME/published"
    if test "$mode" = cancel; then
      echo "$$" > "$HOME/log-pid"
      exec sleep 20
    fi
    exit 0;;
  compose)
    case " $* " in
      *" ps --all --format json "*)
        if test "$mode" = stalled && test -f "$HOME/log-pid"; then
          # Readiness needs two matching inventories after this empty one.
          # Charging the drain to the budget would stop after the first pair.
          if ! test -f "$HOME/empty"; then touch "$HOME/empty"; exit 0; fi
        fi;;
      *" up "*)
        case " $* " in *" --no-start "*) ;; *)
          touch "$HOME/start-phase"
          if test "$mode" != unavailable;then wait_for published;fi
          if test "$mode" = fast-failure || test "$mode" = cancel-drain;then
            echo up >> "$HOME/effects"
            touch "$HOME/compose-exited"
            exit 1
          fi
          if test "$mode" != stalled; then sleep .25; fi;;
        esac;;
    esac;;
esac
"#;
    f.script("docker", &format!("{protocol}\n{DRIVER}"));
    f.script(
        "hack-cli-compat",
        r#"echo replay >> "$HOME/effects";exit 42"#,
    );
    (f, cmd)
}

fn cache_progress(reference: bool, action: &str, mode: &str) -> Vec<Value> {
    let (f, mut cmd) = cached(reference, action, mode);
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{action} {mode} {out:?}");
    assert!(!String::from_utf8_lossy(&out.stderr).contains("untrusted"));
    let lines = parse(&out.stdout, action);
    let phases: Vec<_> = lines
        .iter()
        .filter(|v| v["service"] == "migrate" && v["phase"] != "completed")
        .map(|v| v["phase"].as_str().unwrap())
        .collect();
    let probes = fs::read_to_string(f.path.join("probes")).unwrap_or_default();
    if matches!(mode, "duplicate" | "wrong-id") {
        assert!(phases.is_empty(), "{lines:?}");
        assert_eq!(probes, "events\ninspect\ninspect\n");
    } else if mode == "unavailable" {
        assert!(phases.is_empty(), "{lines:?}");
        assert_eq!(probes, "events\n");
    } else {
        assert_eq!(
            phases,
            ["waiting", "installing", "ready"],
            "{lines:?} {probes}"
        );
        assert_eq!(probes, "events\ninspect\ninspect\nlogs\n");
    }
    assert_eq!(
        fs::read_to_string(f.path.join("effects")).unwrap(),
        "up\nup\n"
    );
    lines
}

#[test]
fn locked_installers_report_verified_phases_on_stderr_without_progress() {
    for (action, flag) in [("up", "--detach"), ("up", "--json"), ("restart", "--json")] {
        let (f, mut cmd) = cache_fixture(false, action, "normal", &[flag]);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{action} {flag} {:?}", out.status);
        let stderr = String::from_utf8(out.stderr).unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            stderr
                .lines()
                .filter_map(|line| line.strip_prefix("Dependency cache migrate: "))
                .collect::<Vec<_>>(),
            ["waiting", "installing", "ready"]
        );
        assert!(!stdout.contains("Dependency cache"));
        for stream in [&stdout, &stderr] {
            assert!(!stream.contains("untrusted installer output"));
            assert!(!stream.contains("HACK_DEPENDENCY_PHASE_V1"));
        }
        if flag == "--json" {
            assert_eq!(serde_json::from_str::<Value>(&stdout).unwrap()["ok"], true);
        }
        assert_eq!(
            fs::read_to_string(f.path.join("effects")).unwrap(),
            "up\nup\n"
        );
    }
}

#[test]
fn compose_failure_drains_verified_installer_output_once_without_replaying() {
    for flags in [&["--detach"][..], &["--json"], &["--progress", "--json"]] {
        let (f, mut cmd) = cache_fixture(false, "up", "fast-failure", flags);
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(!stderr.contains("untrusted installer output"));
        assert!(!stderr.contains("HACK_DEPENDENCY_PHASE_V1"));
        if flags.contains(&"--progress") {
            let rows = parse(&out.stdout, "up");
            assert_eq!(
                rows.iter()
                    .filter(|line| line["service"] == "migrate" && line["phase"] == "failed")
                    .count(),
                1
            );
            assert_eq!(rows.last().unwrap()["error"]["code"], "E_COMPOSE_FAILED");
        } else {
            assert_eq!(
                stderr.matches("Dependency cache migrate: failed").count(),
                1
            );
            if flags.contains(&"--json") {
                assert_eq!(
                    serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["code"],
                    "E_COMPOSE_FAILED"
                );
            }
        }
        assert_eq!(
            fs::read_to_string(f.path.join("effects")).unwrap(),
            "up\nup\n"
        );
    }
}

#[test]
fn losing_the_diagnostic_reader_does_not_change_startup() {
    let (f, mut cmd) = cache_fixture(false, "up", "normal", &["--detach"]);
    let mut child = cmd
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stderr.take());
    assert!(child.wait().unwrap().success());
    assert!(f.path.join("published").is_file());
    assert_eq!(
        fs::read_to_string(f.path.join("effects")).unwrap(),
        "up\nup\n"
    );
}

#[test]
fn a_stalled_log_reader_does_not_hold_the_compose_result() {
    let (f, mut cmd) = cache_fixture(false, "up", "stalled", &["--json"]);
    cmd.env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "1000");
    let began = Instant::now();
    let out = cmd.output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["ok"],
        true
    );
    assert!(began.elapsed() < Duration::from_secs(15));
    assert!(f.path.join("empty").is_file());
    let pid: i32 = fs::read_to_string(f.path.join("log-pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid > 1);
    // SAFETY: signal zero checks that the synthetic reader was reaped.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert_eq!(
        fs::read_to_string(f.path.join("effects")).unwrap(),
        "up\nup\n"
    );
}

#[test]
fn locked_installers_only_report_fresh_verified_frames() {
    for mode in ["normal", "mismatch", "duplicate", "wrong-id", "unavailable"] {
        cache_progress(false, "up", mode);
    }
    cache_progress(false, "restart", "normal");
}

#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn locked_installer_events_match_the_reference() {
    for (action, mode) in [
        ("up", "normal"),
        ("up", "mismatch"),
        ("up", "duplicate"),
        ("up", "wrong-id"),
        ("up", "unavailable"),
        ("restart", "normal"),
    ] {
        assert_eq!(
            cache_progress(false, action, mode),
            cache_progress(true, action, mode)
        );
    }
}

#[test]
fn cancelling_an_installer_feed_reaps_readers_and_never_launches_again() {
    interrupt_feed("cancel", "up\n");
    interrupt_feed("cancel-drain", "up\nup\n");
}

fn interrupt_feed(mode: &str, expected: &str) {
    let (f, mut cmd) = cached(false, "up", mode);
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let pid = loop {
        if let Some(pid) = fs::read_to_string(f.path.join("log-pid"))
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
        {
            break pid;
        }
        if child.try_wait().unwrap().is_some() {
            panic!("{:?}", child.wait_with_output().unwrap());
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    };
    assert!(pid > 1);
    // SAFETY: the test owns the live, unreaped CLI and its synthetic reader.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(130), "{out:?}");
    assert_eq!(
        parse(&out.stdout, "up").last().unwrap()["error"]["code"],
        "E_CANCELLED"
    );
    assert_eq!(
        fs::read_to_string(f.path.join("effects")).unwrap(),
        expected
    );
    // SAFETY: signal zero checks for existence without signalling another process.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}

#[test]
fn interrupted_progress_never_replays_a_dispatched_create() {
    for signal in [libc::SIGTERM, libc::SIGINT, 0] {
        let (f, mut cmd) = request(false, &["up"]);
        f.script(
            "hack-cli-compat",
            r#"echo transfer >> "$HOME/effects"; exit 42"#,
        );
        fs::write(f.path.join("block"), "").unwrap();
        let mut child = cmd
            .arg("--json")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(15);
        while !f.path.join("creating").exists() {
            if child.try_wait().unwrap().is_some() {
                panic!("{:?}", child.wait_with_output().unwrap());
            }
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(20));
        }
        if signal == 0 {
            drop(child.stdout.take());
            fs::write(f.path.join("release"), "").unwrap();
        } else {
            // SAFETY: the CLI was spawned by this test and has not been reaped.
            assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            fs::read_to_string(f.path.join("effects")).unwrap(),
            "up\n",
            "{out:?}"
        );
        assert!(!out.status.success(), "{out:?}");
        if signal != 0 {
            let lines = parse(&out.stdout, "up");
            assert_eq!(out.status.code(), Some(128 + signal));
            let name = if signal == libc::SIGINT {
                "SIGINT"
            } else {
                "SIGTERM"
            };
            assert_eq!(
                *lines.last().unwrap(),
                json!({"ok":false,"error":{"code":"E_CANCELLED","message":format!("Interrupted by {name}.")}})
            );
        }
    }
}
