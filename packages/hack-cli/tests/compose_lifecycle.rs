//! Installed CLI with a recording Docker executable. The compatibility
//! executable is absent. A lock wait belongs to the command that started it.
mod common;
#[path = "common/compose_completion.rs"]
mod completion;
#[path = "common/launch.rs"]
mod launch;
#[path = "compose_lifecycle/lease.rs"]
mod lease;
#[path = "common/pty.rs"]
mod pty;
#[path = "compose_lifecycle/resources.rs"]
mod resources;

use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const STATE: &str = ".hack/.internal/runtime-state.json";
const CLIENT: &str = r#"
test "$PWD" = "$HOME/.hack"
test -z "$(printenv APP_ONLY HACK_HOME || true)"
echo "$*" >> "$HOME/calls"
case "$1" in
 info)
    if test -e "$HOME/swap" && test -e "$HOME/inspected"; then echo other; else echo fixture-daemon; fi ;;
 ps)
    cat "$HOME/rows"
    if test -f "$HOME/after"; then /bin/sh "$HOME/after"; fi ;;
 inspect)
    echo '{"Id":"a1","State":{"Status":"running","StartedAt":"2026-01-02T00:00:00Z"}}'
    echo '{"Id":"a2","State":{"Status":"paused","StartedAt":"0001-01-01T00:00:00Z"}}'
    touch "$HOME/inspected" ;;
 stop)
    if test -f "$HOME/block"; then touch "$HOME/started"; exec sleep 30; fi
    if test -f "$HOME/fail"; then echo a1; echo a; echo a2-extra; echo other; exit 7; fi ;;
 events) exit 25 ;;
 *) exit 95 ;;
esac
"#;

fn row(f: &Fixture, id: &str, state: &str) -> Value {
    json!({"ID":id,"Service":"web","State":state,"Labels":{"com.docker.compose.project.working_dir":f.path.join(".hack"),"com.docker.compose.oneoff":"False"}})
}
fn rows(f: &Fixture, items: &[Value]) {
    fs::write(f.path.join("rows"), serde_json::to_vec(items).unwrap()).unwrap();
}
fn setup() -> Fixture {
    let f = Fixture::new();
    fs::create_dir(f.path.join("state")).unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: app\nservices:\n  web:\n    image: scratch\n  db:\n    image: scratch\n",
    )
    .unwrap();
    f.script("docker", CLIENT);
    let mut unrelated = json!({"ID":"b","Service":"db","State":"running","Labels":{}});
    let mut items = vec![
        row(&f, "a1", "running"),
        row(&f, "a2", "paused"),
        row(&f, "a3", "exited"),
        row(&f, "a4", "created"),
        row(&f, "a5", "dead"),
        unrelated.clone(),
    ];
    unrelated["Service"] = json!("web");
    unrelated["Labels"]["com.docker.compose.oneoff"] = json!("TRUE");
    items.push(unrelated);
    rows(&f, &items);
    let mut entry =
        launch::launch_with_endpoint(&f, "default", json!("unix:///var/run/docker.sock"));
    entry["unrelated"] = json!({"keep":"me"});
    launch::state(&f, &[entry]);
    f
}
fn request(f: &Fixture) -> Command {
    stop_request(f, true)
}
fn stop_request(f: &Fixture, pinned: bool) -> Command {
    let mut cmd = f.cmd();
    cmd.env("APP_ONLY", "caller")
        .env("HACK_HOME", f.path.join("state"))
        .args([
            "--no-interactive",
            "down",
            "--path",
            f.path.to_str().unwrap(),
            "--target",
            "local",
            "--branch",
            "test-copy",
            "--service",
            "web",
        ]);
    if pinned {
        cmd.args(["--expect-compose-project", "app--test-copy"]);
    }
    cmd
}
fn calls(f: &Fixture) -> String {
    fs::read_to_string(f.path.join("calls")).unwrap_or_default()
}
fn bytes(f: &Fixture) -> Vec<u8> {
    fs::read(f.path.join(STATE)).unwrap()
}
fn decode(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"))
}

#[test]
fn exact_replicas_and_execution_receipts_survive_event_query_failure() {
    let f = setup();
    let out = request(&f)
        .args(["--timeout", "0", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?} {:?}", calls(&f));
    let doc = decode(&out);
    let data = &doc["data"];
    assert_eq!(data["composeProject"], "app--test-copy");
    assert_eq!(data["project"], "app");
    assert_eq!(data["branch"], "test-copy");
    assert_eq!(data["services"]["stopped"], json!(["web"]));
    assert_eq!(data["stoppedContainerIds"], json!(["a1", "a2"]));
    assert_eq!(
        data["stoppedContainers"],
        json!([{"id":"a1","startedAt":"2026-01-02T00:00:00Z"}])
    );
    assert!(data["stoppedAt"].is_string());
    let trace = calls(&f);
    assert!(
        trace.contains(
            "ps --all --no-trunc --filter label=com.docker.compose.project=app--test-copy"
        )
    );
    assert_eq!(trace.matches("info --format").count(), 2);
    assert!(trace.contains("stop --timeout 0 -- a1 a2\nevents "));
    let state: Value = serde_json::from_slice(&bytes(&f)).unwrap();
    assert!(state["entries"][0]["serviceMutationId"].is_string());
    assert_eq!(state["entries"][0]["unrelated"]["keep"], "me");
    assert_eq!(
        fs::read_dir(f.path.join("state/autostart-locks"))
            .unwrap()
            .count(),
        0
    );
}
#[test]
fn stopping_a_service_with_an_explicit_overlay_keeps_the_saved_selection() {
    for pinned in [false, true] {
        let f = setup();
        fs::write(
            f.path.join(".hack/hack.env.qa.yaml"),
            "version: 1\nsecretsprovider: project_key\nvalues:\n  web:\n    MODE: explicit\n",
        )
        .unwrap();
        let prior: Value = serde_json::from_slice(&bytes(&f)).unwrap();
        let out = stop_request(&f, pinned)
            .args(["--env", "qa", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{pinned} {out:?}");
        assert_eq!(
            decode(&out)["data"]["stoppedContainerIds"],
            json!(["a1", "a2"])
        );
        let trace = calls(&f);
        assert_eq!(trace.matches("stop --").count(), 1);
        assert_eq!(trace.matches("info --format").count(), 2);
        let after: Value = serde_json::from_slice(&bytes(&f)).unwrap();
        let entry = &after["entries"][0];
        for name in [
            "envName",
            "launchId",
            "composeProject",
            "dockerDaemonIdentity",
            "unrelated",
        ] {
            assert_eq!(entry.get(name), prior["entries"][0].get(name), "{name}");
        }
        assert!(entry["serviceMutationId"].is_string());
    }
}

#[test]
fn stopping_one_service_does_not_wait_for_a_generated_environment_writer() {
    let f = setup();
    let lock = f.path.join(".hack/.internal/compose.env.override.yml.lock");
    let owner = format!("{}\n", std::process::id());
    fs::write(&lock, &owner).unwrap();
    let mut child = request(&f)
        .arg("--json")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            // Release only our synthetic writer so the CLI can settle.
            fs::remove_file(&lock).unwrap();
            let _ = child.wait();
            panic!("service stop waited for an unrelated environment writer");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        decode(&out)["data"]["stoppedContainerIds"],
        json!(["a1", "a2"])
    );
    assert_eq!(calls(&f).matches("stop --").count(), 1);
    assert_eq!(fs::read_to_string(lock).unwrap(), owner);
}

#[test]
fn partial_failure_has_only_confirmed_ids_and_is_never_replayed() {
    let f = setup();
    f.script(
        "hack-cli-compat",
        r#"echo transfer >> "$HOME/calls"; exit 42"#,
    );
    fs::write(f.path.join("fail"), "").unwrap();
    let out = request(&f)
        .env("HACK_DEBUG", "1")
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stderr.is_empty());
    let doc = decode(&out);
    assert_eq!(
        doc["error"]["message"],
        "Could not stop web (Docker exit 7)."
    );
    assert_eq!(doc["error"]["detail"]["stoppedContainerIds"], json!(["a1"]));
    assert_eq!(calls(&f).matches("stop --").count(), 1);
    assert!(!calls(&f).contains("transfer"));
    assert!(
        String::from_utf8(bytes(&f))
            .unwrap()
            .contains("serviceMutationId")
    );
}
#[test]
fn changed_daemon_retracts_only_our_staged_revision() {
    for overlay in [false, true] {
        let f = setup();
        let mut cmd = request(&f);
        if overlay {
            fs::write(
                f.path.join(".hack/hack.env.qa.yaml"),
                "version: 1\nsecretsprovider: project_key\nvalues: {}\n",
            )
            .unwrap();
            cmd.args(["--env", "qa"]);
        }
        let old = bytes(&f);
        fs::write(f.path.join("swap"), "").unwrap();
        let out = cmd.arg("--json").output().unwrap();
        assert!(!out.status.success());
        assert!(
            decode(&out)["error"]["message"]
                .as_str()
                .unwrap()
                .contains("different Docker daemon")
        );
        assert!(!calls(&f).contains("stop --"));
        assert_eq!(old, bytes(&f));
    }
}
#[test]
fn concurrent_updates_and_foreign_matching_replicas_abort_before_stop() {
    for kind in ["config", "revision", "foreign", "lock"] {
        let f = setup();
        let old = bytes(&f);
        match kind{
   "config"=>fs::write(f.path.join("after"),"echo 'services: {}' >docker-compose.yml").unwrap(),
   "revision"=>fs::write(f.path.join("after"),r#"echo '{"entries":[]}' >.internal/runtime-state.json"#).unwrap(),
   "lock"=>fs::write(f.path.join("after"),r#"for name in "$HOME"/state/autostart-locks/*.lock; do echo successor > "$name"; done"#).unwrap(),
   _=>{let mut other=row(&f,"a2","running");other["Labels"]=json!({});rows(&f,&[row(&f,"a1","running"),other]);}
  }
        f.script(
            "hack-cli-compat",
            r#"echo transfer >> "$HOME/calls"; exit 42"#,
        );
        let out = request(&f).arg("--json").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{kind} {out:?}");
        let trace = calls(&f);
        assert!(
            !trace.contains("transfer") && !trace.contains("stop --"),
            "{trace}"
        );
        if kind == "revision" {
            assert_eq!(bytes(&f), b"{\"entries\":[]}\n");
        } else {
            assert_eq!(old, bytes(&f));
        }
        if kind == "lock" {
            assert_eq!(
                fs::read_dir(f.path.join("state/autostart-locks"))
                    .unwrap()
                    .count(),
                2
            );
        }
    }
}
#[test]
fn inactive_service_leaves_state_and_other_services_alone() {
    let f = setup();
    let old = bytes(&f);
    rows(&f, &[row(&f, "idle", "exited")]);
    let out = request(&f).arg("--json").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(decode(&out)["data"]["services"]["stopped"], json!([]));
    assert!(!calls(&f).contains("stop --"));
    assert_eq!(old, bytes(&f));
    let out = request(&f).output().unwrap();
    assert_eq!(out.stdout, b"web stopped\n");
}
#[test]
fn two_clients_serialize_and_cancellation_cannot_undo_a_dispatched_action() {
    let f = setup();
    fs::write(f.path.join("block"), "").unwrap();
    f.script("hack-cli-compat", "exit 42");
    let mut child = request(&f)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !f.path.join("started").exists() {
        if child.try_wait().unwrap().is_some() {
            panic!("early exit {:?}", child.wait_with_output().unwrap());
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    // The pre-admission waiter is Rust as well. Cancelling it must neither
    // transfer to the companion nor interrupt the admitted request.
    let before = bytes(&f);
    let mut competing = request(&f)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(250));
    assert!(competing.try_wait().unwrap().is_none());
    // SAFETY: the contender is our own unreaped child.
    assert_eq!(
        unsafe { libc::kill(competing.id() as i32, libc::SIGINT) },
        0
    );
    assert_eq!(
        competing.wait_with_output().unwrap().status.code(),
        Some(130)
    );
    assert!(child.try_wait().unwrap().is_none());
    assert_eq!(bytes(&f), before);
    assert_eq!(calls(&f).matches("stop --").count(), 1);
    // SAFETY: worker is our own unreaped child.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    assert_eq!(child.wait_with_output().unwrap().status.code(), Some(130));
    assert_eq!(calls(&f).matches("stop --").count(), 1);
    assert!(
        String::from_utf8(bytes(&f))
            .unwrap()
            .contains("serviceMutationId")
    );
    assert_eq!(
        fs::read_dir(f.path.join("state/autostart-locks"))
            .unwrap()
            .count(),
        0
    );
}

const START_CLIENT: &str = r#"
test "$PWD" = "$HOME/.hack"
echo "$*" >> "$HOME/trace"
case "$*" in "version --format "*|"compose version --short") exit 0;; esac
case "$1" in
info)
  if test -f "$HOME/switched"; then echo another-daemon; else echo fixture-daemon; fi ;;
ps)
  if test -f "$HOME/stopped"; then echo "caddy exited"; fi ;;
compose)
  test "$2" = -p && test "$3" = app--test-copy || exit 81
  case " $* " in
    *" up "*)
      test -f .internal/compose.env.override.yml.lock || exit 82
      test "$HACK_ENV_2BCFA4B3E028_MODE" = requested || exit 83
      grep -q 'HACK_ENV_2BCFA4B3E028_MODE' .internal/compose.env.override.yml || exit 84
      grep -q 'serviceMutationId' .internal/runtime-state.json || exit 85
      if test -e "$HOME/before"; then /bin/sh "$HOME/before"; fi ;;
    *" ps --all --no-trunc "*)
      cat "$HOME/rows" ;;
    *" ps --all --format json "*)
      if test -e "$HOME/observations"; then
        head -1 "$HOME/observations"
        tail -n +2 "$HOME/observations" > "$HOME/next"
        mv "$HOME/next" "$HOME/observations"
      else
        cat "$HOME/rows"
      fi ;;
    *) exit 93 ;;
  esac ;;
*) exit 94 ;;
esac
"#;
fn change_fixture() -> Fixture {
    let f = setup();
    f.script("docker", START_CLIENT);
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"dashboard","dev_host":"app.hack"}"#,
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/hack.env.default.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  web:\n    MODE: requested\n",
    )
    .unwrap();
    let mut prior: Value = serde_json::from_slice(&bytes(&f)).unwrap();
    prior["entries"][0]["envFingerprint"] = json!({"version":1,"salt":"1".repeat(32),"services":{"web":"2".repeat(64),"db":"3".repeat(64)}});
    fs::write(f.path.join(STATE), serde_json::to_vec(&prior).unwrap()).unwrap();
    rows(&f, &[row(&f, "a1", "running")]);
    f
}
fn change(f: &Fixture, action: &str) -> Command {
    let mut cmd = f.cmd();
    cmd.env("HACK_HOME", f.path.join("state")).args([
        "--no-interactive",
        action,
        "--path",
        f.path.to_str().unwrap(),
        "--target",
        "local",
        "--branch",
        "test-copy",
        "--expect-compose-project",
        "app--test-copy",
    ]);
    if action == "up" {
        cmd.arg("--detach");
    }
    cmd.arg("web");
    cmd
}
fn trace(f: &Fixture) -> String {
    fs::read_to_string(f.path.join("trace")).unwrap_or_default()
}

#[test]
fn cancelling_a_generated_environment_wait_does_not_start_a_second_client() {
    for command in ["up", "restart"] {
        let f = change_fixture();
        let lock = f.path.join(".hack/.internal/compose.env.override.yml.lock");
        let owner = format!("{}\n", std::process::id());
        fs::write(&lock, &owner).unwrap();
        // Wait for the contender to read our PID. On a cold launch the
        // process may still be loading when a fixed delay expires.
        let backdate = || {
            let times = fs::FileTimes::new().set_accessed(std::time::UNIX_EPOCH);
            fs::File::open(&lock).unwrap().set_times(times).unwrap();
        };
        let read = || lock.metadata().unwrap().accessed().unwrap() > std::time::UNIX_EPOCH;
        backdate();
        assert_eq!(fs::read_to_string(&lock).unwrap(), owner);
        let tracks_reads = read();
        backdate();
        let before = bytes(&f);
        let mut child = change(&f, command)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if tracks_reads {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !read() && Instant::now() < deadline && child.try_wait().unwrap().is_none() {
                thread::sleep(Duration::from_millis(10));
            }
        } else {
            // Mounts with noatime cannot expose the read.
            thread::sleep(Duration::from_millis(500));
        }
        let waiting = !tracks_reads || read();
        assert!(child.try_wait().unwrap().is_none());
        // SAFETY: the contender is our own unreaped child.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
        let out = child.wait_with_output().unwrap();
        assert!(waiting, "{command} did not reach the environment lock");
        assert_eq!(out.status.code(), Some(130), "{command}: {out:?}");
        assert_eq!(fs::read_to_string(&lock).unwrap(), owner);
        assert_eq!(bytes(&f), before);
        assert!(trace(&f).is_empty());
    }
}

#[test]
fn partial_start_with_another_overlay_forgets_only_the_selected_digests() {
    for action in ["up", "restart"] {
        let f = change_fixture();
        f.script(
            "docker",
            &START_CLIENT.replace(" = requested ||", " = alternate ||"),
        );
        fs::write(
            f.path.join(".hack/hack.env.qa.yaml"),
            "version: 1\nsecretsprovider: project_key\nvalues:\n  web:\n    MODE: alternate\n",
        )
        .unwrap();
        let out = change(&f, action)
            .args(["--env", "qa", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{action} {out:?} {}", trace(&f));
        assert_eq!(decode(&out)["data"]["services"]["started"], json!(["web"]));
        assert_eq!(trace(&f).matches(" up ").count(), 2);
        let current = bytes(&f);
        let saved: Value = serde_json::from_slice(&current).unwrap();
        let entry = &saved["entries"][0];
        assert_eq!(entry.get("envName"), Some(&Value::Null));
        assert_eq!(entry["launchId"], "launch");
        assert!(entry["serviceMutationId"].is_string());
        assert_eq!(
            entry["envFingerprint"],
            json!({"version":1,"salt":"1".repeat(32),"services":{"db":"3".repeat(64)}})
        );
        assert!(!String::from_utf8(current).unwrap().contains("alternate"));
    }
}

#[test]
fn scoped_changes_hold_the_reference_lock_across_both_phases_and_update_one_digest() {
    use hack_runtime_core::Hex;
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    for action in ["up", "restart"] {
        let f = change_fixture();
        let out = change(&f, action).arg("--json").output().unwrap();
        let calls = trace(&f);
        assert!(out.status.success(), "{action} {out:?} {calls}");
        let result = decode(&out);
        assert_eq!(result["data"]["action"], action);
        assert_eq!(result["data"]["services"]["started"], json!(["web"]));
        let phases = calls
            .lines()
            .filter_map(|line| line.split_once(" up ").map(|pair| pair.1))
            .collect::<Vec<_>>();
        let create = if action == "up" {
            "--no-start --no-deps web"
        } else {
            "--no-start --force-recreate --no-deps web"
        };
        assert_eq!(phases, [create, "-d --no-build --no-deps web"]);
        assert_eq!(calls.matches(" ps --all --format json").count(), 2);
        assert!(
            !f.path
                .join(".hack/.internal/compose.env.override.yml.lock")
                .exists()
        );
        let refs =
            fs::read_to_string(f.path.join(".hack/.internal/compose.env.override.yml")).unwrap();
        let saved = bytes(&f);
        for value in [
            refs.as_bytes(),
            calls.as_bytes(),
            &out.stderr,
            &out.stdout,
            &saved,
        ] {
            assert!(!String::from_utf8_lossy(value).contains("requested"));
        }
        let state: Value = serde_json::from_slice(&saved).unwrap();
        let entry = &state["entries"][0];
        let fingerprint = &entry["envFingerprint"];
        assert_eq!(fingerprint["salt"], "1".repeat(32));
        assert_eq!(fingerprint["services"]["db"], "3".repeat(64));
        let mut expected = Hmac::<Sha256>::new_from_slice(&[0x11; 16]).unwrap();
        expected.update(b"hack.compose-service-env.v1\0[[\"MODE\",\"requested\"]]");
        assert_eq!(
            fingerprint["services"]["web"],
            format!("{:x}", Hex(expected.finalize().into_bytes()))
        );
        assert_eq!(entry["unrelated"]["keep"], "me");
        assert_eq!(entry["launchId"], "launch");
    }
}

#[test]
fn uncertain_create_forgets_only_the_affected_digest_and_never_starts_or_transfers() {
    for (cause, script) in [
        ("exit", "exit 29"),
        ("engine", r#"touch "$HOME/switched""#),
        (
            "ownership",
            r#"echo '{"ID":"b","State":"running","Service":"web","Labels":{}}' > "$HOME/rows""#,
        ),
        ("inputs", "echo '# edit' >>hack.env.default.yaml"),
        (
            "reference",
            "echo '# edit' >>.internal/compose.env.override.yml",
        ),
        (
            "state",
            r#"echo '{"entries":[]}' >.internal/runtime-state.json"#,
        ),
        ("timeout", "exec sleep 5"),
    ] {
        let f = change_fixture();
        fs::write(f.path.join("before"), script).unwrap();
        f.script(
            "hack-cli-compat",
            r#"echo transfer >> "$HOME/trace"; exit 42"#,
        );
        let out = change(&f, "restart")
            .env("HACK_COMPOSE_IMAGE_TIMEOUT_MS", "1000")
            .arg("--json")
            .output()
            .unwrap();
        let trace = trace(&f);
        assert!(!out.status.success(), "{cause} {out:?}");
        assert_eq!(trace.matches(" up ").count(), 1, "{cause} {trace}");
        assert!(!trace.contains(" up -d") && !trace.contains("transfer"));
        if cause == "exit" {
            assert_eq!(out.status.code(), Some(29));
            assert_eq!(decode(&out)["error"]["detail"], json!({"services":["web"]}));
        }
        if cause == "timeout" {
            assert_eq!(out.status.code(), Some(124));
            assert_eq!(decode(&out)["error"]["code"], "E_STARTUP_TIMEOUT");
        }
        let state: Value = serde_json::from_slice(&bytes(&f)).unwrap();
        if cause == "state" {
            assert_eq!(state, json!({"entries":[]}));
            continue;
        }
        let values = &state["entries"][0]["envFingerprint"]["services"];
        assert!(values.get("web").is_none());
        assert_eq!(values["db"], "3".repeat(64));
    }
}

#[test]
fn startup_requires_stable_replicas_and_reports_a_failed_terminal_state() {
    for final_state in ["running", "exited"] {
        let f = change_fixture();
        let records = [
            row(&f, "old", "running"),
            row(&f, "new", "created"),
            row(&f, "new", final_state),
        ];
        fs::write(
            f.path.join("observations"),
            records.map(|r| r.to_string()).join("\n") + "\n",
        )
        .unwrap();
        let out = change(&f, "up").arg("--json").output().unwrap();
        assert_eq!(trace(&f).matches(" ps --all --format json").count(), 3);
        assert_eq!(out.status.success(), final_state == "running", "{out:?}");
        if final_state == "exited" {
            assert_eq!(decode(&out)["error"]["code"], "E_STARTUP_INCOMPLETE");
            let record: Value =
                serde_json::from_slice(&fs::read(f.path.join("state/activity.jsonl")).unwrap())
                    .unwrap();
            assert_eq!(record["error_code"], "E_STARTUP_INCOMPLETE");
            assert_eq!(record["phase"], "compose.up");
            assert_eq!(record["failed_services"], json!(["web"]));
        }
    }
}
#[test]
fn stale_expectation_and_stopped_proxy_never_start_the_copy() {
    let f = change_fixture();
    let old = bytes(&f);
    let out = f
        .cmd()
        .env("HACK_HOME", f.path.join("state"))
        .args([
            "down",
            "--json",
            "--service",
            "web",
            "--expect-compose-project",
            "app",
        ])
        .output()
        .unwrap();
    assert_eq!(decode(&out)["error"]["code"], "E_USAGE");
    let out = f
        .cmd()
        .env("HACK_HOME", f.path.join("state"))
        .args([
            "restart",
            "--json",
            "--target",
            "local",
            "--expect-compose-project",
            "old",
            "web",
        ])
        .output()
        .unwrap();
    assert_eq!(decode(&out)["error"]["code"], "E_COMPOSE_FAILED");
    assert!(trace(&f).is_empty());
    fs::write(f.path.join("stopped"), "").unwrap();
    let out = change(&f, "restart").arg("--json").output().unwrap();
    assert_eq!(decode(&out)["error"]["code"], "E_GLOBAL_INFRA_DOWN");
    assert_eq!(old, bytes(&f));
    assert!(!trace(&f).contains(" up "));
}

#[test]
fn branch_start_without_a_dev_host_matches_the_setup_diagnostic() {
    let f = setup();
    for verb in ["restart", "up"] {
        let out = change(&f, verb).arg("--json").output().unwrap();
        let doc = decode(&out);
        assert_eq!(doc["error"]["code"], "E_UNEXPECTED");
        assert!(
            doc["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Missing dev_host")
        );
        assert!(calls(&f).is_empty());
    }
}

#[test]
fn up_refuses_an_unowned_copy_before_publishing_either_override() {
    let f = change_fixture();
    let mut other = row(&f, "other", "running");
    other["Service"] = json!("db");
    other["Labels"] = json!({});
    rows(&f, &[row(&f, "a1", "running"), other]);
    let old = bytes(&f);
    let out = change(&f, "up").arg("--json").output().unwrap();
    assert_eq!(
        decode(&out)["error"]["message"],
        "Cannot start this copy: its containers do not all belong to this checkout."
    );
    assert_eq!(bytes(&f), old);
    assert!(
        !f.path
            .join(".hack/.branch/compose.test-copy.runtime.override.yml")
            .exists()
    );
    assert!(
        !f.path
            .join(".hack/.internal/compose.env.override.yml")
            .exists()
    );
    assert!(!trace(&f).contains(" up "));
}

#[test]
fn project_registration_and_resource_receipts_require_exact_ownership() {
    use hack_runtime_core::Hex;
    use sha1::Sha1;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    for foreign in [false, true] {
        let f = change_fixture();
        let id = "a".repeat(64);
        let project = "app--test-copy";
        let cwd = f.path.join(".hack");
        let registry = f.path.join("state/projects.json");
        let labels = json!({"com.docker.compose.project":project,"com.docker.compose.project.working_dir":if foreign{f.path.join("foreign")}else{cwd.clone()},"com.docker.compose.service":"web"});
        let object = json!({"id":id,"labels":labels});
        let client = format!(
            r#"
if test "$1" = ps && test "$2" = -aq; then echo '{id}';exit;fi
if test "$1" = container && test "$2" = inspect; then echo '{object}';exit;fi
{START_CLIENT}"#
        );
        f.script("docker", &client);
        let out = change(&f, "up").arg("--json").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let registered: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        let key = format!(
            "{:x}",
            Hex(Sha1::digest(format!("dashboard\n{}", cwd.display())))
        );
        assert_eq!(registered["projects"][0]["id"], key[..12]);
        assert_eq!(registered["projects"][0]["repoRoot"], json!(f.path));
        assert_eq!(registry.metadata().unwrap().mode() & 0o777, 0o600);
        let digest = |data: Value| {
            format!(
                "{:x}",
                Hex(Sha256::digest(serde_json::to_vec(&data).unwrap()))
            )
        };
        let file = |parts: Value| {
            f.path
                .join("state/resource-receipts")
                .join(format!("{}.json", digest(parts)))
        };
        let history = file(json!(["compose-project-history", "volume", project]));
        let witness: Value = serde_json::from_slice(&fs::read(&history).unwrap()).unwrap();
        assert_eq!(witness[0]["path"], json!(f.path));
        assert_eq!(
            witness[0]["parentInode"],
            f.path.parent().unwrap().metadata().unwrap().ino()
        );
        let receipt = file(json!(["fixture-daemon", "container", id]));
        assert_eq!(receipt.exists(), !foreign);
        if !foreign {
            let data: Value = serde_json::from_slice(&fs::read(receipt).unwrap()).unwrap();
            assert_eq!(data["checkouts"], witness);
            assert_eq!(
                data["fingerprint"],
                digest(json!([id, project, cwd, "web"]))
            );
            assert_eq!(data["branch"], "test-copy");
        }
    }
}

#[test]
fn pull_uses_the_requested_overlay_and_never_publishes_a_launch() {
    let f = change_fixture();
    let state = bytes(&f);
    let layer = |overlay: &str, color: &str| {
        let path = f.path.join(format!(".hack/hack.env.{overlay}.yaml"));
        fs::write(path,format!("version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    COLOR: {color}\n  web:\n    MODE: {color}\n")).unwrap();
    };
    layer("qa", "blue");
    f.script(
        "docker",
        r#"
echo "$*" >> "$HOME/trace"
test "$PWD" = "$HOME/.hack"
test "$COLOR" = blue
test "$HACK_ENV_2BCFA4B3E028_MODE" = blue
test -z "${HACK_ENV_SECRET_KEY+x}"
echo pulled
echo warnings >&2
if test -f "$HOME/fail";then exit 12;fi"#,
    );
    for (json, code) in [(false, 0), (true, 0), (true, 12)] {
        let mut cmd = f.cmd();
        cmd.env("HACK_HOME", f.path.join("state"))
            .env("HACK_ENV_SECRET_KEY", "unused-fixture")
            .args([
                "--no-interactive",
                "pull",
                "--env",
                "qa",
                "--profile",
                "dev, ui,dev",
            ]);
        if json {
            cmd.arg("--json");
        }
        if code != 0 {
            fs::write(f.path.join("fail"), "").unwrap();
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        if json {
            assert_eq!(out.stderr, b"pulled\nwarnings\n");
            let data = decode(&out);
            if code == 0 {
                assert_eq!(data, json!({"ok":true,"data":{"backend":"compose"}}));
            } else {
                assert_eq!(data["error"]["code"], "E_LIFECYCLE_FAILED");
            }
        } else {
            assert_eq!(out.stdout, b"pulled\n");
            assert_eq!(out.stderr, b"warnings\n");
        }
    }
    let project = f.path.join(".hack");
    let args = format!(
        "compose -p app --project-directory {0} -f {0}/docker-compose.yml --profile dev --profile ui pull\n",
        project.display()
    );
    assert_eq!(trace(&f), args.repeat(3));
    assert_eq!(state, bytes(&f));
    assert!(!project.join(".internal/compose.env.override.yml").exists());
    assert!(!f.path.join("state/projects.json").exists());
}

fn attached(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    // Model the normal Docker relay independently of the test root's length.
    // The plugin fallback case overrides TMPDIR with its own long path.
    cmd.env("TMPDIR", "/tmp");
    cmd.env("HACK_HOME", f.path.join("state")).args([
        "--no-interactive",
        "up",
        "--branch",
        "test-copy",
        "web",
    ]);
    cmd
}

#[test]
fn attached_dispatch_releases_locks_and_cannot_publish_over_a_successor() {
    for signal in [0, libc::SIGINT, libc::SIGTERM] {
        let f = change_fixture();
        f.script("hack-cli-compat", "echo replay > replay;exit 42");
        f.script("docker",&START_CLIENT.replace(
            "test -f .internal/compose.env.override.yml.lock || exit 82",
            r#"case " $* " in
                *" -d "*|*" --no-start "*) test -f .internal/compose.env.override.yml.lock || exit 82 ;;
                *)
                    test "$HACK_ENV_2BCFA4B3E028_MODE" = requested || exit 83
                    for path in "$@";do
                        case "$path" in
                            */foreground-env.*.override.yml) cmp "$path" .internal/compose.env.override.yml || exit 84;echo "$path" > "$HOME/alias";;
                        esac
                    done
                    echo 'web  | {'
                    echo 'db  | early'
                    echo 'web  |   "ok":true'
                    echo 'web  | }'
                    echo 'progress' >&2
                    echo "$$" > "$HOME/leader"
                    trap 'echo INT > "$HOME/saw"; exit 130' INT
                    trap 'echo TERM > "$HOME/saw"; exit 143' TERM
                    touch "$HOME/attached"
                    read -r answer || exit 45
                    test "$answer" = finish
                    printf 'tail'
                    exit 0 ;;
             esac"#));
        let mut cmd = attached(&f);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(12);
        while !f.path.join("attached").exists() {
            if child.try_wait().unwrap().is_some() {
                panic!("early exit {:?}", child.wait_with_output().unwrap())
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        let alias = fs::read_to_string(f.path.join("alias")).unwrap();
        let content = fs::read_to_string(alias.trim()).unwrap();
        assert!(content.contains("HACK_ENV_2BCFA4B3E028_MODE") && !content.contains("requested"));
        // Receipt updates briefly reacquire admission after startup. Observe
        // release while the attached client is still blocked on its input.
        let overlay = f.path.join(".hack/.internal/compose.env.override.yml.lock");
        let admission = f.path.join("state/autostart-locks");
        let release_by = deadline.min(Instant::now() + Duration::from_secs(2));
        while overlay.try_exists().unwrap() || fs::read_dir(&admission).unwrap().next().is_some() {
            assert!(
                Instant::now() < release_by,
                "attached startup locks still held"
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            child.try_wait().unwrap().is_none(),
            "attached client exited"
        );
        if signal == 0 {
            use std::io::Write;
            let replacement = change(&f, "up").output().unwrap();
            assert!(replacement.status.success(), "{replacement:?}");
            let successor = bytes(&f);
            child.stdin.take().unwrap().write_all(b"finish\n").unwrap();
            let out = child.wait_with_output().unwrap();
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(bytes(&f), successor);
            assert_eq!(
                out.stdout,
                b"db  | early\nweb  | {\nweb  |   \"ok\":true\nweb  | }\ntail\n"
            );
            assert!(String::from_utf8_lossy(&out.stderr).contains("progress"));
        } else {
            let leader: i32 = fs::read_to_string(f.path.join("leader"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            // SAFETY: this reads the group of the blocked test client.
            let group = unsafe { libc::getpgid(leader) };
            // Hold the input pipe open. EOF would let a child with a lost
            // signal exit on its own, masking an orphaned process group.
            let input = child.stdin.take().unwrap();
            // SAFETY: signal only the test's own unreaped CLI.
            assert_eq!(unsafe { libc::kill(child.id() as i32, signal) }, 0);
            let end = Instant::now() + Duration::from_secs(6);
            while child.try_wait().unwrap().is_none() && Instant::now() < end {
                thread::sleep(Duration::from_millis(15));
            }
            let finished = child.try_wait().unwrap().is_some();
            drop(input);
            let out = child.wait_with_output().unwrap();
            assert_eq!(group, leader, "attached child did not own its group");
            assert!(finished, "cancellation depended on stdin closing");
            assert_eq!(out.status.code(), Some(128 + signal));
            let seen = fs::read_to_string(f.path.join("saw")).unwrap();
            assert_eq!(
                seen.trim(),
                if signal == libc::SIGINT {
                    "INT"
                } else {
                    "TERM"
                }
            );
        }
        assert_eq!(
            trace(&f)
                .lines()
                .filter(|s| s.ends_with(" up --no-deps web"))
                .count(),
            1
        );
        assert!(!f.path.join("replay").exists());
    }
}

#[test]
fn scoped_build_inspection_is_private_and_warns_once_before_dispatch() {
    for action in ["up", "restart"] {
        let f = change_fixture();
        fs::write(
            f.path.join(".hack/docker-compose.yml"),
            "name: app\nservices:\n  web:\n    build: ..\n  db:\n    build: ..\n",
        )
        .unwrap();
        let specific = f.path.join("Custom.dockerignore");
        let ignore = "/.hack/\n!.hack/.internal/keep\n";
        fs::write(&specific, ignore).unwrap();
        fs::write(f.path.join(".dockerignore"), "**\n").unwrap();
        fs::create_dir(f.path.join(".hack-staging")).unwrap();
        let summary = json!({"services":{
            "web":{"build":{"context":f.path,"dockerfile":"Custom","args":{"example":"synthetic probe detail"}}},
            "db":{"build":{"context":f.path,"dockerfile":"Custom"}}
        }});
        fs::write(f.path.join("summary"), summary.to_string()).unwrap();
        f.script(
            "docker",
            &START_CLIENT.replacen(
                "    *\" up \"*)",
                r#"
    *" config --format=json --no-env-resolution web ")
      test "$HACK_ENV_2BCFA4B3E028_MODE" = requested
      echo "synthetic probe detail" >&2
      cat "$HOME/summary" ;;
    *" up "*)"#,
                1,
            ),
        );
        let out = change(&f, action).arg("--json").output().unwrap();
        assert!(out.status.success(), "{action} {out:?}");
        assert_eq!(decode(&out)["data"]["action"], action);
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(!stderr.contains("synthetic probe detail"));
        let warnings: Vec<Value> = stderr
            .lines()
            .filter(|s| s.contains("compose_build_private_files"))
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(warnings.len(), 1, "{stderr}");
        assert_eq!(
            warnings[0]["findings"],
            json!([{"service":"web","ignoreFile":specific,"lines":["/.hack-staging","/.hack/.internal"],"hasExceptions":true}])
        );
        assert_eq!(fs::read_to_string(specific).unwrap(), ignore);
        let calls = trace(&f);
        assert_eq!(
            calls
                .matches(" config --format=json --no-env-resolution web")
                .count(),
            1
        );
        assert!(calls.find(" config ").unwrap() < calls.find(" up --no-start").unwrap());
    }
}

#[test]
fn attached_interrupt_waits_for_survivors_when_compose_exits_early() {
    for mode in [
        "project",
        "service",
        "force",
        "force-before-exit",
        "successor",
        "daemon",
        "foreign",
        "stopped",
        "unconfirmed",
    ] {
        let f = change_fixture();
        rows(&f, &[]);
        let web = "a".repeat(64);
        let db = "b".repeat(64);
        let mut other = row(&f, &db, "running");
        other["Service"] = json!("db");
        let mut one_off = row(&f, &"c".repeat(64), "running");
        one_off["Labels"]["com.docker.compose.oneoff"] = json!("True");
        let mut service = row(&f, &web, "running");
        if mode == "stopped" {
            other["State"] = json!("exited");
            service["State"] = json!("exited");
        }
        if mode == "foreign" {
            service["Labels"]["com.docker.compose.project.working_dir"] = json!(f.path);
        }
        let scoped = mode == "service";
        let expected = if scoped {
            web.clone()
        } else {
            format!("{web} {db}")
        };
        let remaining = if scoped {
            json!([one_off, other])
        } else {
            json!([one_off])
        };
        fs::write(f.path.join("remaining"), remaining.to_string()).unwrap();
        f.script(
            "docker",
            &START_CLIENT
                .replace(
                    "test -f .internal/compose.env.override.yml.lock || exit 82",
                    r#"
                stopping=0
                interrupt() {
                    if test -f "$HOME/wait-for-second" && test "$stopping" = 0; then
                        stopping=1
                    else
                        exit 0
                    fi
                }
                trap interrupt INT
                echo 'attached and running' >&2
                while test "$stopping" = 0; do sleep .05; done
                # macOS sh can drop a second INT inside the first trap.
                : > "$HOME/stopping"
                while :; do sleep .05; done"#,
                )
                .replace(
                    "compose)",
                    &format!(
                        r#"
stop|kill)
    test "$*" = "$1 -- {expected}" || exit 87
    if test "{mode}" = force && test "$1" = stop; then
        touch "$HOME/stopping"
        exec sleep 30
    fi
    if test "{mode}" != unconfirmed; then cp "$HOME/remaining" "$HOME/rows"; fi ;;
compose)"#
                    ),
                )
                .replace(
                    "*\" up \"*)",
                    "*\" config --services \"*) printf 'web\\ndb\\n' ;;\n    *\" up \"*)",
                ),
        );
        let mut cmd = f.cmd();
        // The mock traps the first interrupt and keeps working until the next.
        // Keep the signal on the launcher so it doesn't interrupt its sleeps.
        cmd.env("TMPDIR", "/tmp");
        cmd.env("HACK_HOME", f.path.join("state")).args([
            "--no-interactive",
            "up",
            "--branch",
            "test-copy",
        ]);
        if scoped {
            cmd.arg("web");
        }
        if mode == "force-before-exit" {
            fs::write(f.path.join("wait-for-second"), "").unwrap();
        }
        let mut tty = pty::Pty::spawn(&mut cmd);
        tty.until(|p| p.sent("attached and running"));
        rows(
            &f,
            &[service, other, one_off, row(&f, &"d".repeat(64), "exited")],
        );
        if mode == "successor" {
            let mut state: Value = serde_json::from_slice(&bytes(&f)).unwrap();
            state["entries"][0]["launchId"] = json!("new-launch");
            fs::write(f.path.join(STATE), state.to_string()).unwrap();
        }
        if mode == "daemon" {
            fs::write(f.path.join("switched"), "").unwrap();
        }
        tty.send(b"\x03");
        let force = matches!(mode, "force" | "force-before-exit");
        if force {
            tty.until(|_| f.path.join("stopping").exists());
            tty.send(b"\x03");
        }
        tty.expect_exit(130);
        let calls = trace(&f);
        if matches!(mode, "successor" | "foreign" | "daemon" | "stopped") {
            assert!(
                !calls.contains("stop --") && !calls.contains("kill --"),
                "{calls}"
            );
            assert_eq!(tty.sent("Could not confirm"), mode != "stopped");
            continue;
        }
        if mode == "unconfirmed" {
            assert_eq!(calls.matches("stop --").count(), 1);
            assert!(tty.sent("Could not confirm"), "{calls}");
            continue;
        }
        assert_eq!(
            fs::read_to_string(f.path.join("rows")).unwrap(),
            remaining.to_string(),
            "CLI exited with project containers still running ({mode})"
        );
        assert_eq!(
            calls.matches("stop --").count(),
            usize::from(mode != "force-before-exit"),
            "{calls}"
        );
        assert_eq!(
            calls.matches("kill --").count(),
            usize::from(force),
            "{calls}"
        );
        assert!(!tty.sent("Could not confirm"), "{calls}");
    }
}

#[test]
fn attached_compose_owns_slow_shutdown_and_receives_a_second_interrupt() {
    for (initial, repeat) in [
        (libc::SIGINT, false),
        (libc::SIGINT, true),
        (libc::SIGTERM, true),
    ] {
        let f = change_fixture();
        f.script("hack-cli-compat", "touch \"$HOME/replayed\";exit 42");
        f.script(
            "docker",
            &START_CLIENT.replace(
                "test -f .internal/compose.env.override.yml.lock || exit 82",
                r#"stopping=0
                interrupt() {
                    if test "$stopping" = 1;then
                        echo forced > "$HOME/result"
                        exit 42
                    fi
                    stopping=1
                }
                trap interrupt INT TERM
                echo 'compose interrupt listener' >&2
                while test "$stopping" = 0;do sleep .1;done
                # Signal readiness only after the first trap has returned.
                : > "$HOME/stopping"
                i=0
                while test "$i" -lt 40;do sleep .1;i=$((i+1));done
                echo graceful > "$HOME/result"
                exit 0"#,
            ),
        );
        let mut tty = pty::Pty::spawn(&mut attached(&f));
        tty.until(|p| p.sent("compose interrupt listener"));
        if initial == libc::SIGINT {
            tty.send(b"\x03");
        } else {
            // SAFETY: the harness owns this unreaped foreground process.
            assert_eq!(unsafe { libc::kill(tty.child.id() as i32, initial) }, 0);
        }
        tty.until(|_| f.path.join("stopping").is_file());
        if repeat {
            tty.send(b"\x03");
        }
        tty.expect_exit(128 + initial);
        assert!(tty.sent("Project startup interrupted."));
        assert_eq!(
            fs::read_to_string(f.path.join("result")).unwrap().trim(),
            if repeat { "forced" } else { "graceful" }
        );
        assert!(!f.path.join("replayed").exists());
        assert_eq!(trace(&f).matches(" up --no-deps web").count(), 1);
    }
}

#[test]
fn attached_compose_reaches_the_plugin_when_its_signal_socket_cannot_fit() {
    let f = change_fixture();
    let tmp = f.path.join("long".repeat(25));
    fs::create_dir(&tmp).unwrap();
    fs::write(
        f.path.join("expected-tmp"),
        tmp.as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    f.script(
        "plugin",
        r#"
        trap 'touch "$HOME/plugin-signal"; exit 0' INT TERM
        echo 'plugin listening' >&2
        i=0
        while test "$i" -lt 50; do
            sleep .04 || :
            i=$((i+1))
        done
    "#,
    );
    f.script(
        "docker",
        &START_CLIENT.replace(
            "test -f .internal/compose.env.override.yml.lock || exit 82",
            r#"test "$TMPDIR" = "$(cat "$HOME/expected-tmp")" || exit 81
               trap 'touch "$HOME/launcher-signal"' INT TERM
               "$HOME/plugin" || :
               exit 0"#,
        ),
    );
    let mut tty = pty::Pty::spawn(attached(&f).env("TMPDIR", &tmp));
    tty.until(|p| p.sent("plugin listening"));
    tty.send(b"\x03");
    tty.expect_exit(130);
    assert!(f.path.join("launcher-signal").exists());
    assert_eq!(
        f.path.join("plugin-signal").exists(),
        cfg!(target_os = "macos")
    );
    assert_eq!(trace(&f).matches(" up --no-deps web").count(), 1);
}

#[test]
fn attached_output_loss_stops_the_client_without_signalling_its_plugin_twice() {
    let f = change_fixture();
    f.script(
        "docker",
        &START_CLIENT.replace(
            "test -f .internal/compose.env.override.yml.lock || exit 82",
            r#"(
                trap 'touch "$HOME/direct-signal";exit 0' TERM
                touch "$HOME/plugin"
                i=0
                while test ! -f "$HOME/finish" && test "$i" -lt 160;do
                    sleep .05
                    i=$((i+1))
                done
            ) &
            plugin=$!
            stop() {
                sleep 1
                touch "$HOME/finish"
                wait "$plugin"
                touch "$HOME/stopped"
                exit 0
            }
            trap stop TERM
            while test ! -f "$HOME/plugin";do sleep .05;done
            echo 'web  | foreground output'
            wait "$plugin" || :
            exit 92"#,
        ),
    );
    let mut child = attached(&f)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(f.path.join("stopped").exists());
    assert!(!f.path.join("direct-signal").exists());
    assert_eq!(trace(&f).matches(" up --no-deps web").count(), 1);
}

#[test]
fn attached_session_restores_terminal_on_ctrl_c_and_child_failure() {
    for interrupt in [true, false] {
        let f = change_fixture();
        f.script(
            "docker",
            &START_CLIENT.replace(
                "test -f .internal/compose.env.override.yml.lock || exit 82",
                r#"test -t 0 || exit 97
            trap 'echo stopped > "$HOME/interrupt";exit 130' INT
            stty -echo || exit 98
            echo "client listening" >&2
            read -r input
            test "$input" = finish || exit 99
            exit 7"#,
            ),
        );
        let mut tty = pty::Pty::spawn(&mut attached(&f));
        tty.until(|p| p.sent("client listening"));
        if interrupt {
            tty.send(b"\x03");
            tty.expect_exit(130);
            assert!(f.path.join("interrupt").is_file());
        } else {
            tty.send(b"finish\n");
            tty.expect_exit(7);
        }
        assert_eq!(trace(&f).matches(" up --no-deps web").count(), 1);
    }
}

#[test]
fn failed_or_timed_out_initializers_keep_the_existing_consumer_and_its_receipt() {
    for action in ["up", "restart"] {
        for slow in [false, true] {
            let f = change_fixture();
            fs::write(f.path.join("bun.lock"), "fixture\n").unwrap();
            fs::write(
                f.path.join(".hack/docker-compose.yml"),
                r#"name: app
services:
  web:
    image: scratch
    volumes:
      - type: volume
        source: modules
        target: /pkg
        read_only: true
  db:
    image: scratch
    platform: linux/amd64
    labels:
      hack.dependencies.cache-volume: modules
      hack.dependencies.bootstrap: true
    volumes: [modules:/pkg]
volumes:
  modules: {}
"#,
            )
            .unwrap();
            f.script(
                "docker",
                &START_CLIENT.replace(
                    r#"    *" up "*)"#,
                    r#"
    *" run --rm --no-deps db ")
      test -f .internal/compose.env.override.yml.lock || exit 82
      echo installing
      if test "$WAIT" = yes; then
        trap 'echo yes > "$HOME/ended";exit 0' TERM
        sleep 9
      fi
      exit 29 ;;
    *" up "*)"#,
                ),
            );
            let prior = bytes(&f);
            let mut cmd = change(&f, action);
            cmd.env("WAIT", if slow { "yes" } else { "no" });
            if slow {
                cmd.env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "1000");
            }
            let out = cmd.arg("--json").output().unwrap();
            let calls = trace(&f);
            assert_eq!(
                out.status.code(),
                Some(if slow { 124 } else { 29 }),
                "{action} {out:?} {calls}"
            );
            let result = decode(&out);
            assert_eq!(
                result["error"]["code"],
                if slow {
                    "E_STARTUP_TIMEOUT"
                } else {
                    "E_DEPENDENCY_BOOTSTRAP_FAILED"
                }
            );
            if action == "restart" {
                assert_eq!(result["error"]["detail"], json!({"services":["web"]}));
            } else {
                assert!(result["error"].get("detail").is_none());
            }
            assert!(String::from_utf8_lossy(&out.stderr).contains("installing"));
            assert_eq!(calls.matches(" run --rm --no-deps db").count(), 1);
            assert!(
                !calls.contains(" up ") && !calls.contains(" stop "),
                "{calls}"
            );
            assert_eq!(prior, bytes(&f));
            assert_eq!(f.path.join("ended").exists(), slow);
            assert!(
                !f.path
                    .join(".hack/.internal/compose.env.override.yml.lock")
                    .exists()
            );
        }
    }
}

#[test]
fn interactive_dns_start_runs_only_the_accepted_command_and_rechecks_the_copy() {
    for mode in ["yes", "changed", "failed", "changed-during"] {
        let f = change_fixture();
        let prior = bytes(&f);
        f.script(
            "hack-cli-compat",
            r#"
test "$*" = 'global up'
test -z "${HACK_ENV_SECRET_KEY+x}"
echo invoked >> "$HOME/globals"
case "$MODE" in
  changed-during) echo '{}' > "$HOME/.hack/hack.config.json";;
  failed) exit 8;;
esac"#,
        );
        let mut cmd = f.cmd();
        cmd.env("HACK_HOME", f.path.join("state"))
            .env("HACK_ENV_SECRET_KEY", "SYNTHETIC")
            .env("MODE", mode)
            .args(["up", "-d", "--branch", "test-copy", "web"]);
        let mut term = pty::Pty::spawn(&mut cmd);
        term.until(|p| p.sent("Global DNS/TLS is not running."));
        if mode == "changed" {
            fs::write(f.path.join(".hack/hack.config.json"), "{}").unwrap();
        }
        term.send(b"\r");
        let changed = mode.starts_with("changed");
        term.expect_exit(if changed { 1 } else { 0 });
        assert_eq!(
            fs::read_to_string(f.path.join("globals")).unwrap_or_default(),
            if mode == "changed" { "" } else { "invoked\n" }
        );
        assert_eq!(
            trace(&f).matches(" up ").count(),
            if changed { 0 } else { 2 }
        );
        assert_eq!(term.sent("Global infra failed to start"), mode == "failed");
        if changed {
            assert_eq!(prior, bytes(&f));
        }
    }
}

#[test]
fn selected_services_share_one_mutation_but_keep_separate_fingerprints() {
    use hack_runtime_core::Hex;
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    for action in ["up", "restart"] {
        for fail in [false, true] {
            let f = change_fixture();
            let mut db = row(&f, "b2", "running");
            db["Service"] = json!("db");
            rows(&f, &[row(&f, "a1", "running"), db]);
            let mut prior: Value = serde_json::from_slice(&bytes(&f)).unwrap();
            prior["entries"][0]["envFingerprint"]["services"]["idle"] = json!("4".repeat(64));
            fs::write(f.path.join(STATE), serde_json::to_vec(&prior).unwrap()).unwrap();
            fs::write(f.path.join(".hack/hack.env.default.yaml"),"version: 1\nsecretsprovider: project_key\nvalues:\n  web:\n    MODE: requested\n  db:\n    MODE: alternate\n").unwrap();
            if fail {
                fs::write(f.path.join("before"), "exit 29").unwrap();
            }
            let out = change(&f, action)
                .args(["db", "web", "--json"])
                .output()
                .unwrap();
            let log = trace(&f);
            assert_eq!(
                out.status.code(),
                Some(if fail { 29 } else { 0 }),
                "{action} {out:?} {log}"
            );
            assert_eq!(
                log.matches(" --no-deps web db\n").count(),
                if fail { 1 } else { 2 },
                "{log}"
            );
            assert_eq!(log.matches(" up ").count(), if fail { 1 } else { 2 });
            let state: Value = serde_json::from_slice(&bytes(&f)).unwrap();
            let entry = &state["entries"][0];
            assert_eq!(entry["launchId"], "launch");
            assert!(entry["serviceMutationId"].is_string());
            assert!(entry["unrelated"]["keep"] == "me");
            let fingerprints = &entry["envFingerprint"]["services"];
            assert_eq!(fingerprints["idle"], "4".repeat(64));
            assert_eq!(entry["envFingerprint"]["salt"], "1".repeat(32));
            if fail {
                assert!(fingerprints.get("web").is_none() && fingerprints.get("db").is_none());
                if action == "restart" {
                    assert_eq!(
                        decode(&out)["error"]["detail"],
                        json!({"services":["web","db"]})
                    );
                }
            } else {
                assert_eq!(
                    decode(&out)["data"]["services"]["started"],
                    json!(["db", "web"])
                );
                for (name, value) in [("web", "requested"), ("db", "alternate")] {
                    let mut mac = Hmac::<Sha256>::new_from_slice(&[0x11; 16]).unwrap();
                    mac.update(b"hack.compose-service-env.v1\0");
                    mac.update(
                        serde_json::to_string(&json!([["MODE", value]]))
                            .unwrap()
                            .as_bytes(),
                    );
                    assert_eq!(
                        fingerprints[name],
                        format!("{:x}", Hex(mac.finalize().into_bytes()))
                    );
                }
            }
        }
    }
}

#[test]
fn unknown_service_list_is_reported_once_before_any_create() {
    let f = change_fixture();
    let prior = bytes(&f);
    let out = change(&f, "restart")
        .args(["bad", "other", "bad", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        decode(&out)["error"]["message"],
        "Unknown compose services: bad, other"
    );
    assert!(!trace(&f).contains(" up "));
    assert_eq!(bytes(&f), prior);
}
