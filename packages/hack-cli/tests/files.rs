//! Drive the real binary against a fixture Docker client. No engine, host
//! configuration, runtime home or compatibility executable is required.
mod common;
#[path = "common/launch.rs"]
mod evidence;
use common::Fixture;
use evidence::{launch_with_endpoint, state};
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

fn setup() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: app\nservices:\n  api:\n    image: scratch\n",
    )
    .unwrap();
    fs::write(f.path.join(".hack/hack.env.default.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    DOCKER_CONTEXT: selected\n    APP_VALUE: managed\n").unwrap();
    f.script("hack-cli-compat", "echo handoff >> transfers; exit 42");
    f.script("docker", r#"
root=${0%/*}
test "$PWD" = "$root/.hack"
test -z "${HACK_ENV_SECRET_KEY+x}"
if test -f "$root/config-selects"; then
    test -z "${DOCKER_CONTEXT+x}"
else
    test "$DOCKER_CONTEXT" = selected
fi
echo "$1" >> "$root/calls"
if [ "$1" != compose ]; then
    test -z "${APP_VALUE+x}${INHERITED+x}"
fi
case "$1" in
  compose)
    test "$APP_VALUE" = managed && test "$INHERITED" = caller || exit 9
    test "$*" = "compose -p app--test-copy --project-directory $PWD -f $PWD/docker-compose.yml --profile * ps --quiet --no-trunc --status running --orphans=false api"
    cat "$root/ids" ;;
  inspect)
    test "$2 $3 $4" = "--type container --format"
    cat "$root/replicas"
    if test -e "$root/switch"; then echo "name: changed" > docker-compose.yml; fi ;;
  info)
    test "$2 $3" = "--format {{.ID}}"
    if test -f "$root/retry" && test "$(grep -c '^info$' "$root/calls")" = 1; then exit 1; fi
    cat "$root/daemon" ;;
  context) cat "$root/endpoint" ;;
  volume)
    test "$2 $3 $5" = "inspect --format --"
    cat "$root/volumes" ;;
  exec)
    test "$2" = "$(cat "$root/selected")"
    test "$3 $4 $5 $6 $7 $8 ${10}" = "timeout -k 1 4 sh -c hack-files"
    test "${11}" = "$(cat "$root/path")"
    echo EXEC-CANARY >&2
    if test -e "$root/blocked"; then echo ready > "$root/ready"; exec sleep 20; fi
    cat "$root/output"
    exit "$(cat "$root/exit")" ;;
  *) exit 13 ;;
esac
"#);
    let selected = "c".repeat(64);
    let foreign = "a".repeat(64);
    let later = "b".repeat(64);
    fs::write(
        f.path.join("ids"),
        format!("{foreign}\n{later}\n{selected}\n"),
    )
    .unwrap();
    fs::write(f.path.join("selected"), &selected).unwrap();
    let record = |id: &str, n: &str, working: &str| {
        json!({
        "id":id, "number":n, "workingDir":f.path.join(working), "project":"app--test-copy",
        "service":"api", "state":"running", "oneOff":"False",
        "mounts":[
            {"Type":"bind","Source":format!("/host_mnt{}",f.path.display()),"Destination":"/app"},
            {"Type":"volume","Name":"cache","Destination":"/app/pkg"},
            {"Type":"volume","Name":"e".repeat(64),"Destination":"/app/tmp"},
            {"Type":"bind","Source":f.path.parent(),"Destination":"/app/out"}
        ],
        "tmpfs":{"/app/pkg/private":"rw"}
    }).to_string()
    };
    let rows = [
        record(&foreign, "1", "unrelated"),
        record(&later, "2", ".hack"),
        record(&selected, "1", ".hack"),
    ];
    fs::write(f.path.join("replicas"), rows.join("\n")).unwrap();
    fs::write(
        f.path.join("volumes"),
        format!(
            "{}\n{}",
            json!({"name":"cache","anonymous":""}),
            json!({"name":"e".repeat(64),"anonymous":""})
        ),
    )
    .unwrap();
    fs::write(f.path.join("endpoint"), "unix:///tmp/fixture.sock\n").unwrap();
    fs::write(f.path.join("path"), "--literal $(exit 1)").unwrap();
    fs::write(f.path.join("exit"), "0").unwrap();
    fs::write(f.path.join("output"), b"/app\x0041ed:1:2\0").unwrap();
    f
}

fn command(f: &Fixture, operation: &str, json: bool) -> Command {
    let mut cmd = f.cmd();
    cmd.env("HACK_HOME", f.path.join("home"))
        .env("DOCKER_CONTEXT", "wrong-engine")
        .env("INHERITED", "caller")
        .env("HACK_ENV_SECRET_KEY", "SYNTHETIC")
        .args([
            "files",
            operation,
            "--branch",
            "Test Copy",
            "--expect-compose-project",
            "app--test-copy",
        ]);
    if json {
        cmd.arg("--json");
    }
    cmd.args(["--", "api", "--literal $(exit 1)"]);
    cmd
}

fn machine(f: &Fixture, operation: &str, success: bool) -> Value {
    let out = command(f, operation, true).output().unwrap();
    assert_eq!(out.status.code(), Some(i32::from(!success)), "{out:?}");
    assert!(out.stderr.is_empty());
    assert!(!f.path.join("transfers").exists());
    assert!(!String::from_utf8_lossy(&out.stdout).contains("CANARY"));
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["ok"], success);
    if success {
        assert_eq!(result["data"]["schema"], "hack.files.v1");
        result["data"].clone()
    } else {
        result["error"].clone()
    }
}

#[test]
fn rank_owned_replicas_and_attribute_actual_mounts_only_on_the_local_engine() {
    let f = setup();
    let mut output = String::from("/app\x0041ed:8:3\0");
    for path in ["pkg", "pkg/private", "pkg-x", "tmp", "out", "line\nname"] {
        output.push_str(&format!("/app/{path}\x0081a4:6:32\0"));
    }
    fs::write(f.path.join("output"), output).unwrap();
    let data = machine(&f, "ls", true);
    assert_eq!(data["entry"]["hostPath"], json!(f.path));
    for (path, source) in [
        ("pkg", "volume"),
        ("pkg/private", "container"),
        ("pkg-x", "worktree"),
        ("out", "container"),
        ("tmp", "container"),
        ("line\nname", "worktree"),
    ] {
        let entry = data["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["path"] == format!("/app/{path}"))
            .unwrap();
        assert_eq!(entry["source"], source);
        assert_eq!(entry["sizeBytes"], 6);
        assert_eq!(entry["modifiedAtMs"], 32_000);
        if source != "worktree" {
            assert!(entry["hostPath"].is_null());
        }
    }
    assert_eq!(
        fs::read(f.path.join("calls")).unwrap(),
        b"compose\ninspect\ncontext\nvolume\nexec\n"
    );
    for endpoint in [
        "ssh://example.invalid",
        "unix:///tmp/../fixture",
        "unix:///tmp/%2e",
    ] {
        fs::write(f.path.join("endpoint"), endpoint).unwrap();
        let report = machine(&f, "ls", true);
        assert!(report["entry"]["hostPath"].is_null());
        assert_eq!(report["entry"]["source"], "container");
    }
    let human = command(&f, "ls", false).output().unwrap();
    assert!(human.status.success() && human.stderr.is_empty());
    assert!(
        String::from_utf8(human.stdout)
            .unwrap()
            .contains("container\t\"line\\nname\"\n")
    );
}

#[test]
fn raw_text_has_no_added_newline_and_binary_or_truncated_content_needs_json() {
    let f = setup();
    let header = b"/app/log\x0081a4:1:42\0";
    let output = f.path.join("output");
    fs::write(
        &output,
        [header.as_slice(), "\u{feff}line\r\nlast".as_bytes()].concat(),
    )
    .unwrap();
    let text = command(&f, "cat", false).output().unwrap();
    assert!(text.status.success() && text.stderr.is_empty());
    assert_eq!(text.stdout, "\u{feff}line\r\nlast".as_bytes());
    for (bytes, encoded) in [
        (vec![0, 1, 255], "AAH/"),
        (vec![0xff], "/w=="),
        (vec![0xf0, 0x9f], "8J8="),
    ] {
        fs::write(&output, [header.as_slice(), &bytes].concat()).unwrap();
        let content = machine(&f, "cat", true);
        assert_eq!(content["encoding"], "base64");
        assert_eq!(content["content"], encoded);
        assert_eq!(content["truncated"], false);
        let human = command(&f, "cat", false).output().unwrap();
        assert_eq!(human.status.code(), Some(1));
        assert!(human.stdout.is_empty());
        assert_eq!(human.stderr,b"ERROR: E_USAGE: Use --json to read binary files or the first 64 KiB of large files.\n");
    }
    let prefix = "x".repeat(65535);
    fs::write(
        output,
        [header.as_slice(), prefix.as_bytes(), &[226, 130]].concat(),
    )
    .unwrap();
    let content = machine(&f, "cat", true);
    assert_eq!(content["encoding"], "utf8");
    assert_eq!(content["content"], prefix);
    assert_eq!(content["truncated"], true);
    let human = command(&f, "cat", false).output().unwrap();
    assert!(human.stdout.is_empty() && !human.status.success());
}

#[test]
fn corrupt_or_incomplete_observations_never_return_partial_bytes_or_replay() {
    let f = setup();
    for output in [
        &b"/app\x0041ed:1:1\0/child\x0081a4:1:1"[..],
        b"/bad\xff\x0081a4:1:1\0",
        b"/app/../file\x0081a4:1:1\0",
        b"/file\x0081a4:9007199254740992:1\0",
        b"/file\x0081a4:3:9007199254741\0",
    ] {
        fs::write(f.path.join("output"), output).unwrap();
        assert_eq!(machine(&f, "ls", false)["code"], "E_COMPOSE_OUTPUT_INVALID");
    }
    fs::write(f.path.join("output"), b"/CANARY\x0081a4:1:1\0CANARY").unwrap();
    for (status, code) in [
        ("65", "E_USAGE"),
        ("66", "E_COMPOSE_FAILED"),
        ("75", "E_COMPOSE_FAILED"),
        ("77", "E_PERMISSION"),
        ("124", "E_COMPOSE_FAILED"),
        ("125", "E_COMPOSE_FAILED"),
    ] {
        fs::write(f.path.join("exit"), status).unwrap();
        assert_eq!(machine(&f, "cat", false)["code"], code);
    }
    fs::write(f.path.join("exit"), "0").unwrap();
    fs::write(f.path.join("output"), vec![b'X'; 2 * 1024 * 1024 + 1]).unwrap();
    let error = machine(&f, "ls", false);
    assert_eq!(
        error["message"],
        "The directory listing exceeds the file browser's limits."
    );
    assert_eq!(
        fs::read_to_string(f.path.join("calls"))
            .unwrap()
            .lines()
            .filter(|s| *s == "exec")
            .count(),
        12
    );
}

#[test]
fn drift_and_unowned_replicas_never_reach_exec() {
    let f = setup();
    let path = f.path.join("replicas");
    let text = fs::read_to_string(&path).unwrap();
    for (key, value) in [
        ("app--test-copy", "wrong"),
        ("running", "paused"),
        ("False", "True"),
        ("api", "db"),
    ] {
        fs::write(&path, text.replace(key, value)).unwrap();
        assert_eq!(machine(&f, "ls", false)["code"], "E_SERVICE_NOT_FOUND");
    }
    fs::write(&path, &text).unwrap();
    let volumes = f.path.join("volumes");
    let valid = fs::read(&volumes).unwrap();
    fs::write(&volumes, b"").unwrap();
    assert_eq!(machine(&f, "ls", false)["code"], "E_COMPOSE_OUTPUT_INVALID");
    fs::write(&volumes, valid).unwrap();
    fs::write(f.path.join("switch"), "").unwrap();
    assert_eq!(machine(&f, "ls", false)["code"], "E_COMPOSE_FAILED");
    assert!(
        !fs::read_to_string(f.path.join("calls"))
            .unwrap()
            .lines()
            .any(|s| s == "exec")
    );
}

#[test]
fn usage_and_native_refusals_precede_docker_and_legacy_selection_is_left_intact() {
    let f = setup();
    for (service, code) in [
        ("-invalid", "E_USAGE"),
        ("api", "E_NATIVE_PROJECT_UNSUPPORTED"),
    ] {
        let out = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "native")
            .args(["files", "ls", "--json", "--", service, "."])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["code"],
            code
        );
    }
    let out = f
        .cmd()
        .args([
            "files",
            "ls",
            "--json",
            "--expect-compose-project",
            "old",
            "api",
            ".",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["code"],
        "E_COMPOSE_FAILED"
    );
    fs::write(f.path.join(".hack/.env"), "").unwrap();
    let handoff = command(&f, "ls", true).output().unwrap();
    assert_eq!(handoff.status.code(), Some(42));
    assert_eq!(fs::read(f.path.join("transfers")).unwrap(), b"handoff\n");
    assert!(!f.path.join("calls").exists());
}

#[test]
fn interruption_of_the_pinned_read_is_terminal() {
    let f = setup();
    fs::write(f.path.join("blocked"), "").unwrap();
    let mut child = command(&f, "cat", true)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(8);
    while !f.path.join("ready").exists() {
        assert!(child.try_wait().unwrap().is_none() && Instant::now() < until);
        thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: the fixture owns this unreaped CLI process.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(143));
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
    assert!(!f.path.join("transfers").exists());
    assert_eq!(
        fs::read(f.path.join("calls")).unwrap(),
        b"compose\ninspect\ncontext\nvolume\nexec\n"
    );
}

fn launch(f: &Fixture) -> Value {
    launch_with_endpoint(f, "selected", Value::Null)
}

#[test]
fn a_pinned_launch_checks_settings_then_retries_only_an_inconclusive_daemon_probe() {
    let f = setup();
    let record = launch(&f);
    state(&f, std::slice::from_ref(&record));
    let old = f
        .cmd()
        .args([
            "files",
            "ls",
            "--json",
            "--branch",
            "test-copy",
            "--expect-compose-project",
            "missing",
            "api",
            ".",
        ])
        .output()
        .unwrap();
    assert_eq!(old.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&old.stdout).unwrap()["error"]["code"],
        "E_COMPOSE_FAILED"
    );
    assert!(!f.path.join("calls").exists() && !f.path.join("transfers").exists());
    let mut stale = record.clone();
    stale["dockerEngineSelection"] = json!("unmatched");
    state(&f, &[stale]);
    let failure = machine(&f, "ls", false);
    assert_eq!(failure["code"], "E_USAGE");
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .contains("different Docker connection settings")
    );
    assert!(!f.path.join("calls").exists());

    state(&f, &[record]);
    fs::write(f.path.join("daemon"), "fixture-daemon\n").unwrap();
    fs::write(f.path.join("retry"), "").unwrap();
    assert_eq!(machine(&f, "ls", true)["entry"]["path"], "/app");
    assert_eq!(
        fs::read(f.path.join("calls")).unwrap(),
        b"info\ninfo\ncompose\ninspect\ncontext\nvolume\nexec\n"
    );

    fs::write(f.path.join("calls"), "").unwrap();
    fs::remove_file(f.path.join("retry")).unwrap();
    fs::write(f.path.join("daemon"), "FOREIGN-CANARY").unwrap();
    let failure = machine(&f, "ls", false);
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .starts_with("This copy is using a different Docker daemon")
    );
    assert_eq!(fs::read(f.path.join("calls")).unwrap(), b"info\n");

    fs::write(f.path.join("calls"), "").unwrap();
    fs::write(f.path.join("daemon"), "<no value>").unwrap();
    let failure = machine(&f, "ls", false);
    assert!(
        failure["message"]
            .as_str()
            .unwrap()
            .contains("no daemon ID")
    );
    assert_eq!(fs::read(f.path.join("calls")).unwrap(), b"info\ninfo\n");
}

#[test]
fn a_pinned_launch_follows_docker_metadata_links_and_uses_the_original_read_limits() {
    use hack_runtime_core::Hex;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::symlink;

    let f = setup();
    fs::write(f.path.join("config-selects"), "").unwrap();
    fs::write(
        f.path.join(".hack/hack.env.default.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    APP_VALUE: managed\n",
    )
    .unwrap();
    fs::write(f.path.join("daemon"), "fixture-daemon").unwrap();
    let cfg = f.path.join(".docker");
    let key = format!("{:x}", Hex(Sha256::digest(b"selected")));
    let dir = cfg.join("contexts/meta").join(key);
    fs::create_dir_all(&dir).unwrap();
    let config = f.path.join("config-source");
    let endpoint = f.path.join("endpoint-source");
    symlink(&config, cfg.join("config.json")).unwrap();
    symlink(&endpoint, dir.join("meta.json")).unwrap();
    fs::write(
        &config,
        br#"{"currentContext":"selected","other":"CANARY"}"#,
    )
    .unwrap();
    let original =
        r#"{"Endpoints":{"docker":{"Host":"unix:///tmp/fixture.sock","SkipTLSVerify":true}}}"#;
    let mut bounded = original.as_bytes().to_vec();
    bounded.resize(1024 * 1024, b' ');
    fs::write(&endpoint, &bounded).unwrap();

    let run = |success| {
        fs::write(f.path.join("calls"), "").unwrap();
        let out = command(&f, "ls", true)
            .env_remove("DOCKER_CONTEXT")
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(if success { 0 } else { 1 }),
            "{out:?}"
        );
        assert!(out.stderr.is_empty() && !f.path.join("transfers").exists());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("CANARY"));
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        let calls = fs::read(f.path.join("calls")).unwrap();
        if success {
            assert_eq!(reply["data"]["entry"]["path"], "/app");
            assert_eq!(calls, b"info\ncompose\ninspect\ncontext\nvolume\nexec\n");
        } else {
            assert_eq!(reply["error"]["code"], "E_USAGE");
            assert!(calls.is_empty());
        }
    };
    state(
        &f,
        &[launch_with_endpoint(
            &f,
            "selected",
            json!(["unix:///tmp/fixture.sock", true]),
        )],
    );
    run(true);
    fs::write(
        &endpoint,
        br#"{"Endpoints":{"docker":{"Host":"changed-CANARY"}}}"#,
    )
    .unwrap();
    run(false);
    state(&f, &[launch(&f)]);
    bounded.push(b' ');
    fs::write(&endpoint, &bounded).unwrap();
    run(true);
    fs::remove_file(&endpoint).unwrap();
    run(true);
    fs::write(&endpoint, b"not a document").unwrap();
    run(true);
    state(
        &f,
        &[launch_with_endpoint(
            &f,
            "default",
            json!("unix:///var/run/docker.sock"),
        )],
    );
    fs::remove_file(&config).unwrap();
    run(true);
}

#[test]
fn an_unrepresentable_settings_path_defers_before_a_pinned_docker_probe() {
    let f = setup();
    state(&f, &[launch(&f)]);
    let out = command(&f, "ls", true)
        .env("DOCKER_CONFIG", f.path.join("user\nconfig"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(42));
    assert!(out.stdout.is_empty() && out.stderr.is_empty());
    assert_eq!(fs::read(f.path.join("transfers")).unwrap(), b"handoff\n");
    assert!(!f.path.join("calls").exists());
}

#[test]
fn a_saved_copy_owns_its_latest_base_and_overlay_even_after_the_default_changes() {
    let f = setup();
    let saved = launch(&f);
    let mut old = saved.clone();
    old["launchComposeBase"] = json!("old");
    old["composeProject"] = json!("old--test-copy");
    old["envName"] = json!("wrong");
    old["updatedAt"] = json!("2025-01-01T10:00:00.000Z");
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: changed\nservices:\n  api:\n    image: scratch\n",
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"env":{"defaultOverlay":"wrong"}}"#,
    )
    .unwrap();
    let layer = |name: &str, value: &str| {
        format!(
            "version: 1\nenvironment: {name}\nsecretsprovider: project_key\nvalues:\n  global:\n    APP_VALUE: {value}\n"
        )
    };
    fs::write(
        f.path.join(".hack/hack.env.wrong.yaml"),
        layer("wrong", "unexpected"),
    )
    .unwrap();
    let invoke = || {
        let out = f
            .cmd()
            .env("INHERITED", "caller")
            .args([
                "files",
                "ls",
                "--json",
                "--branch",
                "Test Copy",
                "--",
                "api",
                "--literal $(exit 1)",
            ])
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"]["entry"]["path"],
            "/app"
        );
        assert!(!f.path.join("transfers").exists());
    };
    state(&f, &[saved.clone(), old.clone()]);
    invoke();
    // The same association selects the named overlay ahead of both the
    // default and the project's base values.
    let base = f.path.join(".hack/hack.env.default.yaml");
    fs::write(
        &base,
        fs::read_to_string(&base)
            .unwrap()
            .replace("managed", "incorrect"),
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/hack.env.qa.yaml"),
        layer("qa", "managed"),
    )
    .unwrap();
    let mut named = saved;
    named["envName"] = json!("qa");
    state(&f, &[old, named]);
    invoke();
    let calls = fs::read_to_string(f.path.join("calls")).unwrap();
    assert_eq!(calls.lines().filter(|s| *s == "exec").count(), 2);
    assert!(!calls.contains("info"));
}

#[test]
fn only_a_pinned_candidate_defaults_to_compose_without_data_discovery() {
    let f = setup();
    let candidate = |cmd: &mut Command| {
        cmd.env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", &f.binary)
            .env("HACK_NATIVE_BINARY", f.path.join("native"))
            .env("HACK_CANDIDATE_CLI_HOME", f.path.join("candidate"))
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("runtime"));
    };
    let mut bound = command(&f, "ls", true);
    candidate(&mut bound);
    let out = bound.output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    f.script("docker", r#"echo "inventory-$1" >> "$HOME/calls"; exit 76"#);
    let mut ordinary = f.cmd();
    candidate(&mut ordinary);
    let out = ordinary
        .args(["files", "ls", "--json", "api", "."])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["code"],
        "E_COMPOSE_FAILED"
    );
    assert!(!f.path.join("transfers").exists());
    assert_eq!(
        fs::read(f.path.join("calls")).unwrap(),
        b"compose\ninspect\ncontext\nvolume\nexec\ninventory-info\n"
    );
}

#[test]
fn engine_selection_and_candidate_activation_precede_file_argument_validation() {
    let f = setup();
    let candidate = |service: &str| {
        let mut cmd = f.cmd();
        cmd.env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", &f.binary)
            .env("HACK_NATIVE_BINARY", f.path.join("native"))
            .env("HACK_CANDIDATE_CLI_HOME", f.path.join("candidate"))
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("runtime"))
            .args(["files", "ls", "--json", "--", service, "."]);
        cmd
    };
    let mismatched = candidate("-bad")
        .env("HACK_RUNTIME_BACKEND", "native")
        .env("HACK_NATIVE_HOME", f.path.join("another"))
        .output()
        .unwrap();
    assert_eq!(mismatched.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&mismatched.stdout).unwrap()["error"]["code"],
        "E_CONFIG_INVALID"
    );
    fs::write(
        f.path.join(".hack/hack.config.json"),
        br#"{"runtime":{"engine":"invalid"}}"#,
    )
    .unwrap();
    let invalid = f
        .cmd()
        .args(["files", "ls", "--json", "--", "-bad", "."])
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(42));

    fs::remove_file(f.path.join(".hack/docker-compose.yml")).unwrap();
    fs::remove_file(f.path.join(".hack/hack.config.json")).unwrap();
    let path = f.path.join(".hack/hack.project.json");
    fs::write(&path, br#"{"schema_version":1,"name":"authored"}"#).unwrap();
    let ordinary = candidate("api").output().unwrap();
    assert_eq!(ordinary.status.code(), Some(1));
    let error = |out: &std::process::Output| {
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"].clone()
    };
    assert_eq!(error(&ordinary)["code"], "E_NATIVE_PROJECT_UNSUPPORTED");
    assert_eq!(
        error(&ordinary)["message"],
        "Files are available for running Compose services."
    );
    let bound = f
        .cmd()
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_ENTRYPOINT", &f.binary)
        .env("HACK_NATIVE_BINARY", f.path.join("native"))
        .args([
            "files",
            "ls",
            "--json",
            "--expect-compose-project",
            "authored",
            "api",
            ".",
        ])
        .output()
        .unwrap();
    assert_eq!(bound.status.code(), Some(1));
    assert_eq!(error(&bound)["code"], "E_NATIVE_PROJECT_UNSUPPORTED");
    assert!(
        error(&bound)["message"]
            .as_str()
            .unwrap()
            .contains("legacy format")
    );
    fs::write(
        &path,
        br#"{"schema_version":1,"name":"authored","runtime":{"engine":"native"}}"#,
    )
    .unwrap();
    let native = candidate("api").output().unwrap();
    assert_eq!(native.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&native.stdout).unwrap()["error"]["code"],
        "E_NATIVE_PROJECT_UNSUPPORTED"
    );
    // Only the malformed engine setting still needs the configuration owner.
    assert_eq!(fs::read(f.path.join("transfers")).unwrap(), b"handoff\n");
    assert!(!f.path.join("calls").exists());
}
