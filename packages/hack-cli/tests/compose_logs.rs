//! Isolated Docker transport. Require a marker even for empty logs so that
//! running another engine or the compatibility CLI cannot pass.
mod common;
#[path = "compose_logs/lifecycle.rs"]
mod lifecycle;
#[path = "common/pty.rs"]
mod pty;
use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const DOCKER: &str = r#"
test "$PWD" = "$HOME/.hack"
test -z "${APP_ONLY+x}${DEMO+x}${ROLE+x}${HACK_ENV_SECRET_KEY+x}${HACK_HOME+x}${COMPOSE_PROFILES+x}"
test "$1" = compose
if read -r input; then exit 92; fi
echo "$*" >> "$HOME/calls"
if test -e "$HOME/transport";then
    test "$DOCKER_CONTEXT" = qa
    test "$PATH" = "$HOME:/usr/bin:/bin"
fi
cat "$HOME/log"
cat "$HOME/err" >&2
exit "$(cat "$HOME/status")"
"#;

fn setup() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: shop\nservices:\n  api:\n    image: scratch\n  worker:\n    image: scratch\n",
    )
    .unwrap();
    for name in ["log", "err"] {
        fs::write(f.path.join(name), b"").unwrap();
    }
    fs::write(f.path.join("status"), b"0").unwrap();
    f.script("docker", DOCKER);
    f.script(
        "hack-cli-compat",
        r#"echo transfer >> "$HOME/transfers";exit 42"#,
    );
    f
}

fn cmd(f: &Fixture) -> Command {
    let mut command = f.cmd();
    command
        .env("HACK_HOME", f.path.join("state"))
        .env("HACK_ENV_SECRET_KEY", "SYNTHETIC")
        .env("APP_ONLY", "local")
        .arg("logs");
    command
}

fn calls(f: &Fixture) -> String {
    assert!(!f.path.join("transfers").exists());
    fs::read_to_string(f.path.join("calls")).unwrap()
}
fn events(output: &Output) -> Vec<Value> {
    stream(output, false)
}

fn stream(output: &Output, follow: bool) -> Vec<Value> {
    let records: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(records[0]["type"], "start");
    assert_eq!(records[0]["schema"], "hack.logs.v1");
    assert_eq!(records[0]["follow"], follow);
    assert_eq!(records.last().unwrap()["type"], "end");
    for event in &records {
        assert!(event["ts"].as_str().unwrap().ends_with('Z'));
    }
    records
}

#[test]
fn saved_base_and_transport_are_selected_without_loading_the_compose_model() {
    let f = setup();
    let dir = f.path.join(".hack");
    let internal = dir.join(".internal");
    fs::create_dir(&internal).unwrap();
    fs::write(
        internal.join("runtime-state.json"),
        json!({"entries":[{
            "composeProject":"running","launchBranch":null,"launchComposeBase":"running",
            "envName":"qa","updatedAt":"2026-01-01T00:00:00Z"
        }]})
        .to_string(),
    )
    .unwrap();
    fs::write(dir.join("hack.env.default.yaml"),"version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    DEMO: global-value\n    DOCKER_CONTEXT: base\n  api:\n    ROLE: service-value\n").unwrap();
    fs::write(dir.join("hack.env.qa.yaml"),"version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n  global:\n    PATH: relative\n    HOME: elsewhere\n    DOCKER_CONTEXT: qa\n    COMPOSE_PROFILES: a,a,b\n").unwrap();
    fs::write(f.path.join("transport"), "").unwrap();
    f.script(".hack/docker", "exit 98");
    for (profile, expected) in [
        ("", "--profile a --profile a --profile b"),
        (" load,db,load ", "--profile load --profile db"),
    ] {
        fs::write(f.path.join("calls"), "").unwrap();
        let out = cmd(&f)
            .env(
                "PATH",
                format!(".:relative:{}:/usr/bin:/bin", f.path.display()),
            )
            .env("COMPOSE_PROFILES", "inherited")
            .args([
                "--compose",
                "--no-follow",
                "--services",
                " worker,api,worker ",
                "--profile",
                profile,
                "api",
                "--tail",
                "0x10",
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
        assert_eq!(
            calls(&f),
            format!(
                "compose -p running {expected} logs --tail 16 --timestamps --no-color worker api\n"
            )
        );
    }
}

#[test]
fn text_is_lossy_utf8_per_pipe_and_preserves_large_lines_and_exit_status() {
    let f = setup();
    let mut expected = "x".repeat(170_000);
    expected.push_str("🍏\n\n�\nend\n");
    let mut bytes = b"\xef\xbb\xbf".to_vec();
    bytes.extend_from_slice(&vec![b'x'; 170_000]);
    bytes.extend_from_slice("🍏\r\n\n".as_bytes());
    bytes.extend_from_slice(b"\xff\nend\r");
    fs::write(f.path.join("log"), bytes).unwrap();
    fs::write(f.path.join("err"), b"\xef\xbb\xbfnotice\r\nlast").unwrap();
    fs::write(f.path.join("status"), "23").unwrap();
    let out = cmd(&f).args(["--tail=bad", "extra"]).output().unwrap();
    assert_eq!(out.status.code(), Some(23));
    assert!(out.stdout == expected.as_bytes());
    assert_eq!(out.stderr, b"notice\nlast\n");
    assert_eq!(
        calls(&f),
        "compose -p shop logs --tail 200 --timestamps --no-color extra\n"
    );
}

#[test]
fn json_uses_the_original_timestamp_and_keeps_stream_and_replica_identity() {
    let f = setup();
    let stamp = "2026-01-02T03:04:05.000001Z";
    let line = format!(
        r#"shop--dev-api-worker-12  | {stamp} {{"level":40,"msg":"ready","n":1.25,"ok":true,"nested":[1]}}"#
    );
    fs::write(f.path.join("log"), format!("\n{line}\r\n   \n")).unwrap();
    fs::write(f.path.join("err"), "plain stderr").unwrap();
    let out = cmd(&f)
        .args([
            "--json",
            "--branch",
            "dev",
            "--services",
            "api,worker,api",
            "extra",
        ])
        .output()
        .unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    let rows = events(&out);
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert_eq!(row["project"], "shop--dev");
        assert_eq!(row["backend"], "compose");
        assert_eq!(row["branch"], "dev");
    }
    assert_eq!(rows[0]["services"], json!(["api", "worker", "extra"]));
    let stdout = rows
        .iter()
        .find(|r| r["entry"]["stream"] == "stdout")
        .unwrap();
    assert_eq!(stdout["ts"], stamp);
    assert_eq!(
        stdout["entry"],
        json!({
            "project":"shop--dev","service":"api-worker","instance":"12","raw":line,
            "timestamp":stamp,"source":"compose","stream":"stdout","message":"ready","level":"warn",
            "fields":{"n":"1.25","ok":"true"}
        })
    );
    let stderr = rows
        .iter()
        .find(|r| r["entry"]["stream"] == "stderr")
        .unwrap();
    assert_eq!(
        stderr["entry"],
        json!({"project":"shop--dev","source":"compose","stream":"stderr","message":"plain stderr","raw":"plain stderr"})
    );
    assert_eq!(rows[3]["reason"], "eof");
    assert_eq!(
        calls(&f),
        "compose -p shop--dev logs --tail 200 --timestamps --no-color api worker extra\n"
    );
}

#[test]
fn byte_cap_cuts_both_fields_on_code_points_and_removes_parsed_fields() {
    let f = setup();
    fs::write(
        f.path.join("log"),
        "api-1 | {\"msg\":\"é🍏!\",\"n\":1,\"level\":50}\n🍏🍏\n",
    )
    .unwrap();
    fs::write(f.path.join("status"), "7").unwrap();
    let out = cmd(&f)
        .args(["--json", "--max-line-bytes", "5"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7));
    let rows = events(&out);
    assert_eq!(rows[0]["max_line_bytes"], 5);
    assert_eq!(rows[1]["entry"]["level"], "error");
    assert_eq!(rows[1]["entry"]["raw"], "api-1");
    assert_eq!(rows[1]["entry"]["message"], "é");
    for row in &rows[1..3] {
        assert_eq!(row["entry"]["truncated"], true);
        assert!(row["entry"].get("fields").is_none());
    }
    assert_eq!(rows[2]["entry"]["raw"], "🍏");
    assert_eq!(rows[3]["reason"], "exit:7");
    assert_eq!(calls(&f).lines().count(), 1);
}

#[test]
fn multiline_groups_release_each_original_line_after_interleaved_services() {
    let f = setup();
    fs::write(
        f.path.join("log"),
        "shop-api-1 | {\nworker-2 | live\nshop-api-1 | \"ok\":true\nshop-api-1 | }\nworker-2 | [\n",
    )
    .unwrap();
    let json = cmd(&f).arg("--json").output().unwrap();
    let rows = events(&json);
    let payloads: Vec<_> = rows
        .iter()
        .filter_map(|row| row["entry"]["message"].as_str())
        .collect();
    assert_eq!(payloads, ["live", "{", "\"ok\":true", "}", "["]);
    let pretty = cmd(&f).arg("--pretty").output().unwrap();
    assert_eq!(pretty.stdout,b"[shop/worker#2] live\n[shop/api#1] {\n[shop/api#1] \"ok\":true\n[shop/api#1] }\n[shop/worker#2] [\n");
    assert_eq!(calls(&f).lines().count(), 2);
}

#[test]
fn only_an_implicit_failed_driver_diagnostic_requests_the_disabled_loki_fallback() {
    let f = setup();
    let line = "Docker: configured logging driver does not support reading";
    fs::write(f.path.join("err"), format!("api | {line}\n{line}\n")).unwrap();
    fs::write(f.path.join("status"), "5").unwrap();
    let raw = cmd(&f).arg("--compose").output().unwrap();
    assert_eq!(raw.status.code(), Some(5));
    assert_eq!(raw.stderr, format!("api | {line}\n{line}\n").as_bytes());
    let out = cmd(&f).arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let rows = events(&out);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[1]["entry"]["message"], line);
    assert_eq!(rows[2]["type"], "error");
    assert_eq!(rows[2]["backend"], "loki");
    let message = rows[2]["message"].as_str().unwrap();
    assert!(message.contains("Loki is disabled") && message.contains("hack global up --logging"));
    assert_eq!(out.stderr, format!("{message}\n").as_bytes());
    assert_eq!(rows[3]["backend"], "compose");
    assert_eq!(rows[3]["reason"], "exit:1");
    fs::write(f.path.join("status"), "0").unwrap();
    let ok = cmd(&f).output().unwrap();
    assert!(ok.status.success());
    assert_eq!(ok.stderr, raw.stderr);
    assert_eq!(calls(&f).lines().count(), 3);
}

#[test]
fn invalid_format_and_missing_docker_fail_before_the_first_event() {
    let f = setup();
    for opts in [
        ["--json", "--pretty"],
        ["--json", "--max-line-bytes=0"],
        ["--json", "--max-line-bytes=1.5"],
        ["--json", "--max-line-bytes=1048577"],
    ] {
        let out = cmd(&f).args(opts).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "E_USAGE");
        assert!(out.stderr.is_empty());
    }
    let out = cmd(&f).args(["--max-line-bytes", "5"]).output().unwrap();
    assert_eq!(
        out.stderr,
        b"ERROR: --max-line-bytes requires --json.\nSee `hack logs --help` for usage.\n"
    );
    let out = cmd(&f)
        .env("PATH", ".:relative")
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["error"]["code"], "E_DOCKER_UNAVAILABLE");
    assert!(!f.path.join("calls").exists() && !f.path.join("transfers").exists());
}

#[test]
fn a_service_after_bare_tail_stays_positional_even_with_a_later_count() {
    let f = setup();
    for args in [&["--tail", "api"][..], &["--tail", "api", "--tail", "3"]] {
        let out = cmd(&f).args(args).output().unwrap();
        assert!(out.status.success(), "{out:?}");
    }
    assert_eq!(
        calls(&f),
        "compose -p shop logs --tail 200 --timestamps --no-color api\ncompose -p shop logs --tail 3 --timestamps --no-color api\n"
    );
}

#[test]
fn time_windows_preserve_user_input_and_send_docker_compatible_units() {
    let f = setup();
    for (since, until, args) in [
        ("1 W", "2d", "--since 168h --until 48h"),
        (" 03 M ", "2S", "--since 03m --until 2s"),
        (
            "2026-01-02T00:00:00Z",
            "2026-01-02T02:00:01+02:00",
            "--since 2026-01-02T00:00:00Z --until 2026-01-02T02:00:01+02:00",
        ),
    ] {
        fs::write(f.path.join("calls"), "").unwrap();
        let out = cmd(&f)
            .args(["--json", "--since", since, "--until", until, "api"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let rows = events(&out);
        assert_eq!(rows[0]["since"], since);
        assert_eq!(rows[0]["until"], until);
        assert_eq!(
            calls(&f),
            format!("compose -p shop logs --tail 200 --timestamps --no-color {args} api\n")
        );
    }
}

#[test]
fn disabled_queries_and_invalid_ranges_never_start_a_reader() {
    let f = setup();
    for (args, code) in [
        (&["--query", "sample"][..], "E_LOGGING_OFF"),
        (&["--loki"], "E_LOGGING_OFF"),
        (&["--since", "10m", "--until", "12m"], "E_USAGE"),
        (&["--compose", "--since", "1d"], "E_USAGE"),
        (&["--compose", "--query", "sample"], "E_USAGE"),
        (&["--until", "5m", "--follow"], "E_USAGE"),
    ] {
        let out = cmd(&f).arg("--json").args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"]["code"], code);
        assert!(!String::from_utf8_lossy(&out.stdout).contains("sample"));
    }
    assert!(!f.path.join("calls").exists() && !f.path.join("transfers").exists());
}

#[test]
fn unsupported_selections_transfer_before_any_read() {
    let f = setup();
    for args in [
        &["--timestamps"][..],
        &["--since", "unknown-date"],
        &["--until", "unknown-date"],
        &["--expect-compose-project", "shop", "--since", "3m"],
    ] {
        let out = cmd(&f).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(42), "{args:?}");
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
    }
    let external = cmd(&f).env("HACK_LOKI_URL", "").output().unwrap();
    assert_eq!(external.status.code(), Some(42));
    fs::create_dir_all(f.path.join("state/logging")).unwrap();
    assert_eq!(cmd(&f).output().unwrap().status.code(), Some(42));
    fs::write(
        f.path.join("state/hack.config.json"),
        r#"{"logging":{"enabled":"false"}}"#,
    )
    .unwrap();
    assert!(cmd(&f).output().unwrap().status.success());
    // A missing supervisor journal still requires the full diagnostic.
    fs::create_dir_all(f.path.join(".hack/.internal/lifecycle/supervisor-state")).unwrap();
    assert_eq!(
        cmd(&f).arg("--compose").output().unwrap().status.code(),
        Some(42)
    );
    assert_eq!(
        fs::read_to_string(f.path.join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

fn stop(mode: &str, follow: bool) {
    let f = setup();
    f.script(
        "docker",
        r#"
# Start the descendant before signaling readiness. Otherwise TERM can
# arrive just before a new sleep starts and the shell defers its trap
# until after the CLI's grace period. The marker requires both exits.
sleep 10 &
sleeper=$!
trap 'wait "$sleeper" || :; echo reaped > "$HOME/end";exit 0' TERM
echo logs >> "$HOME/calls"
if test -e "$HOME/chatty"; then
    cat "$HOME/chatty"
fi
wait "$sleeper"
exit 97
"#,
    );
    if mode == "stalled" {
        fs::write(f.path.join("chatty"), "long line\n".repeat(200_000)).unwrap();
    }
    let mut child = cmd(&f)
        .arg(if follow { "--follow" } else { "--no-follow" })
        .arg("--json")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !f.path.join("calls").exists() {
        assert!(child.try_wait().unwrap().is_none() && Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    if mode == "closed" {
        drop(child.stdout.take());
    } else {
        if mode == "stalled" {
            thread::sleep(Duration::from_millis(150));
        }
        // SAFETY: this is the unreaped wrapper started above.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    }
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(if mode == "closed" { 0 } else { 143 }),
        "{mode}"
    );
    assert!(out.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("\"type\":\"end\""));
    assert_eq!(calls(&f), "logs\n");
    assert!(f.path.join("end").exists(), "{mode} follow={follow}");
}

#[test]
fn cancellation_and_a_closed_pager_stop_the_owned_group_without_replay() {
    for mode in ["idle", "closed", "stalled"] {
        stop(mode, false);
        stop(mode, true);
    }
}
