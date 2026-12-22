//! Exercise the installed command boundary. None of these fixtures can start
//! the real Docker client, even if it happens to be installed on the host.
mod common;
use common::Fixture;
use serde_json::{Value, json};
use std::{fs, process::Command};

const PROJECT: &str = "name: apples
services:
  migrate:
    image: scratch
  api:
    image: scratch
    depends_on:
      migrate:
        condition: service_completed_successfully
";

fn ps(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.env("PATH", &f.path)
        .env("HACK_HOME", f.path.join("state"))
        .arg("ps");
    cmd
}

fn project(yaml: &str) -> Fixture {
    let f = Fixture::new();
    fs::write(f.path.join(".hack/docker-compose.yml"), yaml).unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        br#"{"name":"second","runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    f
}

#[test]
fn one_read_keeps_architecture_evidence_waits_and_the_selected_scope() {
    let f = project(PROJECT);
    f.script(
        "docker",
        r#"
test -z "${HACK_CANDIDATE_DEFAULT+x}${HACK_CANDIDATE_CLI_HOME+x}${HACK_CANDIDATE_NATIVE_HOME+x}"
test -z "${HACK_NATIVE_BINARY+x}${HACK_NATIVE_HOME+x}"
test -z "${HACK_ENV_SECRET_KEY+x}${HACK_GATEWAY_TOKEN+x}${HACK_SECRETS_FILE_KEY+x}"
test -z "${HACK_TAILSCALE_AUTH_KEY+x}${HACK_GATEWAY_STATIC_TOKEN+x}"
test -z "${HACK_AUTOSTART_PROJECT_ID+x}${HACK_DAEMON_LOGIN_SERVICE+x}"
test "$HACK_RUNTIME_BACKEND" = compose
case "$1" in
compose)
  test "$PWD" = "$HOME/.hack"
  printf '%s\n' "$@" >> "$HOME/args"
  echo '{"Service":"migrate","ID":"ffff","State":"running"}'
  echo '[{"Service":"api","ID":"ca11","State":"Created","Labels":{"z":1,"x":2}},{"ID":"--unsafe"}]'
  ;;
version) test "$*" = 'version --format {{json .Server.Arch}}'; echo '"aarch64"';;
inspect)
  test "$6" = ffff && test "$7" = ca11 && test "$#" = 7 || exit 45
  echo '{"id":"ffff11","image":"sha256:01"}'
  echo '{"id":"ca1111","image":"sha256:02"}'
  exit 1;;
image)
  test "$5" = sha256:01 && test "$6" = sha256:02 && test "$#" = 6 || exit 46
  echo '{"id":"sha256:01","arch":"arm64"}'
  echo '{"id":"sha256:02","arch":"x64"}'
  exit 1;;
*) exit 99;;
esac"#,
    );
    let mut cmd = ps(&f);
    for key in [
        "HACK_ENV_SECRET_KEY",
        "HACK_GATEWAY_TOKEN",
        "HACK_SECRETS_FILE_KEY",
        "HACK_TAILSCALE_AUTH_KEY",
        "HACK_GATEWAY_STATIC_TOKEN",
        "HACK_AUTOSTART_PROJECT_ID",
        "HACK_DAEMON_LOGIN_SERVICE",
    ] {
        cmd.env(key, "fixture");
    }
    let out = cmd
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
        .env("HACK_CANDIDATE_CLI_HOME", f.path.join("cli"))
        .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("runtime"))
        .env("HACK_NATIVE_BINARY", f.path.join("native"))
        .env("HACK_NATIVE_HOME", f.path.join("elsewhere"))
        .args([
            "--json",
            "--profile",
            "demo, qa, demo,,",
            "--branch",
            "Ticket/Fix_01",
        ])
        .output()
        .unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["project"], "apples");
    assert_eq!(doc["branch"], "ticket-fix-01");
    assert_eq!(doc["composeProject"], "apples--ticket-fix-01");
    assert_eq!(doc["waiting"], json!({"api":["migrate"]}));
    assert_eq!(doc["items"][1]["emulated"], true);
    assert!(doc["items"][0].get("emulated").is_none());
    assert_eq!(doc["items"][2], json!({"ID":"--unsafe"}));
    let args = fs::read_to_string(f.path.join("args")).unwrap();
    let dir = f.path.join(".hack");
    assert_eq!(
        args,
        format!(
            "compose\n-p\napples--ticket-fix-01\n--project-directory\n{0}\n-f\n{0}/docker-compose.yml\n--profile\ndemo\n--profile\nqa\nps\n--all\n--format\njson\n",
            dir.display()
        )
    );
}

#[test]
fn malformed_and_failed_listings_are_not_replayed_or_echoed() {
    let f = project(PROJECT);
    f.script("hack-cli-compat", "echo replay >> \"$HOME/calls\"; exit 52");
    f.script(
        "docker",
        r#"
echo "$1" >> "$HOME/calls"
echo '{"Service":"never-quote-command"}'
echo 'partial-output'
echo 'warning: never-quote-warning' >&2
echo "$DIAGNOSTIC" >&2
exit "$CODE""#,
    );
    let cases = [
        ("0", "", "E_COMPOSE_OUTPUT_INVALID"),
        (
            "2",
            "bad interpolation of fixture-value",
            "E_COMPOSE_FAILED",
        ),
        ("124", "", "E_DOCKER_UNAVAILABLE"),
        ("1", "permission denied to some file", "E_PERMISSION"),
        (
            "1",
            "Cannot connect to the Docker daemon at tcp://fixture-user:credential@host fixture-value",
            "E_DOCKER_UNAVAILABLE",
        ),
    ];
    for (code, detail, expected) in cases {
        let out = ps(&f)
            .env("DIAGNOSTIC", detail)
            .env("EXAMPLE_AUTH", "fixture-value")
            .env("CODE", code)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stderr.is_empty());
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"]["code"], expected);
        let body = String::from_utf8(out.stdout).unwrap();
        for omitted in [
            "never-quote",
            "partial-output",
            "fixture-value",
            "fixture-user",
            "credential",
        ] {
            assert!(!body.contains(omitted));
        }
        if detail.starts_with("Cannot") {
            assert!(body.contains("tcp://[REDACTED]@host [REDACTED]"));
        }
    }
    assert_eq!(
        fs::read_to_string(f.path.join("calls")).unwrap(),
        "compose\n".repeat(cases.len())
    );
}

#[test]
fn debug_does_not_change_status_or_pass_through_partial_output() {
    let f = project(PROJECT);
    f.script(
        "hack-cli-compat",
        "echo transfer >> \"$HOME/calls\";exit 84",
    );
    f.script(
        "docker",
        r#"
test "$1" = compose
echo status >> "$HOME/calls"
echo 'not a service report'
echo 'private-example' >&2
"#,
    );
    let mut previous = None;
    for setting in ["", "0", "off", "yes", "1"] {
        let out = ps(&f)
            .env("HACK_DEBUG", setting)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{setting}");
        assert!(out.stderr.is_empty());
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "E_COMPOSE_OUTPUT_INVALID");
        assert!(!doc.to_string().contains("private-example"));
        if let Some(expected) = previous.as_ref() {
            assert_eq!(&out.stdout, expected);
        }
        previous = Some(out.stdout);
    }
    assert_eq!(
        fs::read_to_string(f.path.join("calls")).unwrap(),
        "status\n".repeat(5)
    );
}

#[test]
fn terminal_report_groups_replicas_and_keeps_exit_codes_without_inspecting_images() {
    let f = project(PROJECT);
    f.script("docker",r#"
echo "$1" >> "$HOME/calls"
echo '[{"Service":"migrate","State":"running","ID":"1234"},{"Service":"api","State":"created"},{"Service":"api","State":"exited","ExitCode":17}]'"#);
    let out = ps(&f).arg("--wide").output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    for word in [
        "SERVICE",
        "EXIT CODE",
        "api (1/2)",
        "api (2/2)",
        "created (waiting for migrate)",
        "exited (17)",
        "2 services",
    ] {
        assert!(text.contains(word), "{text}");
    }
    assert_eq!(
        fs::read_to_string(f.path.join("calls")).unwrap(),
        "compose\n"
    );
}

#[test]
fn nested_compose_project_uses_the_enclosing_worktree_or_declines_before_docker() {
    let f = Fixture::new();
    let primary = f.path.join("root");
    fs::create_dir(&primary).unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .env_clear()
            .env("HOME", &f.path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(&primary)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=git@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);
    git(&["worktree", "add", "-q", "-b", "topic/nested", "../linked"]);
    git(&["worktree", "add", "-q", "--detach", "../detached"]);
    f.script("docker", r#"printf "%s\n" "$*" >> "$HOME/read"; echo '[]'"#);
    f.script("hack-cli-compat", "exit 42");
    let probe = |tree: &str| {
        let path = f.path.join(tree).join("apps/api");
        let dir = path.join(".hack");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("docker-compose.yml"), PROJECT).unwrap();
        fs::write(
            dir.join("hack.config.json"),
            br#"{"runtime":{"engine":"compose"}}"#,
        )
        .unwrap();
        let mut c = ps(&f);
        c.env("PATH", format!("{}:/usr/bin:/bin", f.path.display()))
            .current_dir(&path);
        c
    };
    let linked = probe("linked").arg("--json").output().unwrap();
    assert!(linked.status.success(), "{linked:?}");
    let doc: Value = serde_json::from_slice(&linked.stdout).unwrap();
    assert_eq!(doc["composeProject"], "apples--topic-nested");
    let base = probe("root").arg("--json").output().unwrap();
    assert!(base.status.success(), "{base:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&base.stdout).unwrap()["composeProject"],
        "apples"
    );
    assert_eq!(probe("linked").status().unwrap().code(), Some(42));
    assert_eq!(
        probe("detached").arg("--json").status().unwrap().code(),
        Some(42)
    );
    let calls = fs::read_to_string(f.path.join("read")).unwrap();
    assert_eq!(calls.lines().count(), 2);
    assert!(calls.starts_with("compose -p apples--topic-nested "));
}

#[test]
fn incomplete_capture_preserves_a_failed_exit_and_never_invents_a_json_error() {
    let f = project(PROJECT);
    f.script(
        "docker",
        r#"
echo "$1" >> "$HOME/read"
echo "permission denied to fixture" >&2
/bin/cat "$HOME/large"
exit "$CODE""#,
    );
    fs::write(f.path.join("large"), vec![b'x'; 4 * 1024 * 1024 + 1]).unwrap();
    for (code, expected) in [("2", "E_PERMISSION"), ("0", "E_COMPOSE_FAILED")] {
        let out = ps(&f).arg("--json").env("CODE", code).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"]["code"], expected, "{doc}");
        assert!(!doc.to_string().contains("exited 0"));
    }
    assert_eq!(
        fs::read_to_string(f.path.join("read")).unwrap(),
        "compose\ncompose\n"
    );
}

#[test]
fn unknown_inputs_defer_before_reading_docker() {
    for extra in [
        "include: other.yml\n",
        "services:\n  api:\n    extends: base\n",
        "services:\n  api:\n    depends_on:\n      x: {condition: ${CHOICE}}\n",
    ] {
        let f = project(extra);
        f.script("docker", "echo bad > \"$HOME/read\"; exit 1");
        f.script("hack-cli-compat", "exit 29");
        assert_eq!(ps(&f).arg("--json").status().unwrap().code(), Some(29));
        assert!(!f.path.join("read").exists());
    }
}
