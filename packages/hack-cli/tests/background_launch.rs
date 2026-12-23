//! Exercise the installed CLI and detached worker together. The synthetic
//! Docker client never contacts an engine. The Linux rehearsal covers that.
mod common;

use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

const DRIVER: &str = r#"
case " $* " in
  *" ps "*)
    if test -e "$HOME/change"; then
      printf '\n# new input\n' >> hack.env.default.yaml
    fi
    echo '{"Service":"web","State":"running"}';;
  *" HACK_BACKGROUND_STOP_PROBE=1 "*)
    echo probe >> "$HOME/cleanup";;
  *" inspect "*)
    if test -e "$HOME/labels" && ! test -e "$HOME/cleanup"; then
      cat "$HOME/labels"
    else
      echo 'no such object' >&2
      exit 1
    fi;;
  *" rm "*)
    echo "$*" >> "$HOME/cleanup";;
  *" exec "*|*" run "*)
    echo one >> "$HOME/starts"
    if read -r line; then exit 81; fi
    while test -e "$HOME/hold"; do sleep .1; done
    if test -e "$HOME/slow"; then
      echo ready
      exec /bin/sleep 15
    fi
    if test -e "$HOME/flood"; then
      dd if=/dev/zero bs=65536 count=144 2>/dev/null | tr '\000' 'x'
      echo drained > "$HOME/drained"
      exit 0
    fi
    printf 'masked-'
    sleep .3
    printf 'data-value 🙂\n'
    echo larger-value >&2
    exit 7;;
  *) exit 92;;
esac
"#;

fn fixture() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"app","dev_host":"app.hack","internal":{"tls":false,"dns":false}}"#,
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: app\nservices:\n  web:\n    image: scratch\n",
    )
    .unwrap();
    f.script("hack-cli-compat", "exit 85");
    f.script("docker", DRIVER);
    f
}
fn managed(f: &Fixture) {
    fs::write(f.path.join(".hack/hack.env.default.yaml"),json!({
        "version":1,"secretsprovider":"project_key",
        "values":{"global":{"MODE":"masked-data","ALT":"data-value"},"web":{"MORE":"larger-value"}}
    }).to_string()).unwrap();
}
fn cli(f: &Fixture) -> Command {
    let mut c = f.cmd();
    // This fixture implements Compose, not a Docker inventory probe.
    c.env("HACK_RUNTIME_BACKEND", "compose")
        .env("HACK_HOME", f.path.join("profile"))
        .env("HACK_COMMAND_CALLER", "sample")
        .env("HACK_NO_INTERACTIVE", "1")
        .env(
            "DOCKER_HOST",
            format!("unix://{}/none.sock", f.path.display()),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}
fn submit(f: &Fixture, op: &str, key: &str, flags: &[&str]) -> Command {
    let mut c = cli(f);
    c.args([op, "--detach", "--json", "--request-key", key])
        .args(flags)
        .args(["web", "echo", "hello"]);
    c
}
fn data(out: Output) -> Value {
    assert!(out.status.success(), "{out:?}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true);
    v["data"].clone()
}
fn refused(out: Output, code: &str) {
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["error"]["code"], code, "{v}");
}
fn start(f: &Fixture, op: &str, key: &str, flags: &[&str]) -> String {
    let r = data(submit(f, op, key, flags).output().unwrap());
    assert_eq!(r["reused"], false);
    r["commandId"].as_str().unwrap().into()
}
fn follow(f: &Fixture, id: &str) -> Vec<Value> {
    let out = cli(f)
        .args([
            "commands",
            "read",
            id,
            "--follow",
            "--wait-ms",
            "10000",
            "--json",
        ])
        .output()
        .unwrap();
    if !out.status.success() {
        let response = serde_json::from_slice::<Value>(&out.stdout).unwrap_or_default();
        panic!(
            "follow: status {:?}, code {:?}, stdout {} bytes, stderr {} bytes",
            out.status.code(),
            response.pointer("/error/code").and_then(Value::as_str),
            out.stdout.len(),
            out.stderr.len()
        );
    }
    let mut events: Vec<Value> = std::str::from_utf8(&out.stdout)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(events.pop().unwrap()["ended"], true);
    assert_eq!(
        events
            .iter()
            .filter(|e| e["type"] == "command.ended")
            .count(),
        1
    );
    events
}
fn until(mut ready: impl FnMut() -> bool) {
    let begin = Instant::now();
    while !ready() {
        assert!(
            begin.elapsed() < Duration::from_secs(8),
            "worker did not settle"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
}
fn single(f: &Fixture) {
    assert_eq!(fs::read_to_string(f.path.join("starts")).unwrap(), "one\n");
}

#[test]
fn both_launchers_mask_split_and_overlapping_values_before_publishing() {
    for op in ["exec", "run"] {
        let f = fixture();
        managed(&f);
        let id = start(&f, op, "one", &["--stall-after-ms", "80"]);
        let events = follow(&f, &id);
        let end = &events.last().unwrap()["payload"];
        assert_eq!(end["exitCode"], 7);
        assert_eq!(end["outcome"], "failed");
        assert_eq!(end["containerProcess"], "stopped");
        let dir = f.path.join("profile/commands").join(&id);
        for (name, expected) in [
            ("stdout", "***************** 🙂\n"),
            ("stderr", "************\n"),
        ] {
            let text: String = events
                .iter()
                .filter(|e| e["type"] == "command.output" && e["payload"]["stream"] == name)
                .map(|e| e["payload"]["text"].as_str().unwrap())
                .collect();
            assert_eq!(text, expected);
            assert_eq!(fs::read_to_string(dir.join(name)).unwrap(), expected);
        }
        for file in fs::read_dir(dir).unwrap().flatten() {
            let Ok(bytes) = fs::read(file.path()) else {
                continue;
            };
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o077, 0);
            for value in ["masked-data", "data-value", "larger-value"] {
                assert!(!bytes.windows(value.len()).any(|v| v == value.as_bytes()));
            }
        }
        let reused = data(
            submit(&f, op, "one", &["--stall-after-ms", "80"])
                .output()
                .unwrap(),
        );
        assert_eq!(reused["commandId"], id);
        assert_eq!(reused["reused"], true);
        refused(
            submit(&f, op, "one", &["--workdir", "/data"])
                .output()
                .unwrap(),
            "E_REQUEST_CONFLICT",
        );
        single(&f);
    }
}

#[test]
fn a_delayed_publisher_keeps_one_receipt_for_a_keyed_run() {
    let f = fixture();
    // Change the generated file during the first service probe. The next
    // contender publishes the canonical override after the short fallback
    // wait has elapsed. Either caller can receive the original receipt.
    f.script(
        "docker",
        &DRIVER.replace(
            "    if test -e \"$HOME/change\"; then",
            r#"    if ! test -e "$HOME/observed"; then
      printf '\n# competing writer\n' >> .internal/compose.runtime.override.yml
      touch "$HOME/observed"
    fi
    if test -e "$HOME/change"; then"#,
        ),
    );
    let first = submit(&f, "run", "delayed", &[]).spawn().unwrap();
    until(|| f.path.join("observed").exists());
    std::thread::sleep(Duration::from_millis(1500));
    let second = data(submit(&f, "run", "delayed", &[]).output().unwrap());
    let first = data(first.wait_with_output().unwrap());
    let id = first["commandId"].as_str().unwrap();
    assert_eq!(second["commandId"], id);
    assert_ne!(
        first["reused"].as_bool().unwrap(),
        second["reused"].as_bool().unwrap()
    );
    follow(&f, id);
    single(&f);
}

#[test]
fn racing_submissions_reuse_one_receipt_and_one_process() {
    for op in ["run", "exec"] {
        let f = fixture();
        let calls: Vec<_> = (0..5)
            .map(|_| submit(&f, op, "shared", &[]).spawn().unwrap())
            .collect();
        let outputs: Vec<_> = calls
            .into_iter()
            .map(|child| child.wait_with_output().unwrap())
            .collect();
        let receipts: Vec<_> = outputs.into_iter().map(data).collect();
        let id = receipts[0]["commandId"].as_str().unwrap();
        follow(&f, id);
        assert_eq!(receipts.iter().filter(|v| v["reused"] == false).count(), 1);
        assert!(receipts.iter().all(|v| v["commandId"] == id));
        single(&f);
    }
}

#[test]
fn file_input_and_stale_environment_cannot_start_or_transfer() {
    for op in ["exec", "run"] {
        let f = fixture();
        managed(&f);
        let input = fs::File::open(f.path.join(".hack/hack.config.json")).unwrap();
        refused(
            submit(&f, op, "input", &[]).stdin(input).output().unwrap(),
            "E_USAGE",
        );
        fs::write(f.path.join("change"), "").unwrap();
        refused(
            submit(&f, op, "stale", &[]).output().unwrap(),
            "E_COMPOSE_FAILED",
        );
        assert!(!f.path.join("starts").exists());
        assert!(!f.path.join("profile/commands/keys").exists());
    }
}

#[test]
fn global_capture_off_and_zero_retention_preserve_request_identity() {
    let f = fixture();
    fs::create_dir(f.path.join("profile")).unwrap();
    let global = f.path.join("profile/hack.config.json");
    fs::write(&global, r#"{"backgroundCommands":{"capture":"off"}}"#).unwrap();
    refused(
        submit(&f, "exec", "one", &["--capture", "full"])
            .output()
            .unwrap(),
        "E_CAPTURE_DISABLED",
    );
    let id = start(&f, "exec", "one", &[]);
    let events = follow(&f, &id);
    assert_eq!(events.last().unwrap()["payload"]["suppressed"], true);
    let dir = f.path.join("profile/commands").join(id);
    for stream in ["stdout", "stderr"] {
        assert!(!dir.join(stream).exists());
    }
    assert!(events.iter().all(|e| e["type"] != "command.output"));
    single(&f);
    fs::write(&global, r#"{"backgroundCommands":{"retentionHours":0}}"#).unwrap();
    let id = start(&f, "run", "two", &[]);
    let dir = f.path.join("profile/commands").join(id);
    until(|| {
        fs::read_to_string(dir.join("events.jsonl")).is_ok_and(|s| s.contains("command.ended"))
    });
    refused(
        submit(&f, "run", "two", &[]).output().unwrap(),
        "E_RESULT_EXPIRED",
    );
    assert!(dir.join("expired.json").is_file());
    assert!(!dir.join("stdout").exists());
    assert_eq!(
        fs::read_to_string(f.path.join("starts")).unwrap(),
        "one\none\n"
    );
}

#[test]
fn cancellation_stall_and_timeout_end_once() {
    for (op, flags, outcome) in [
        ("exec", ["--stall-after-ms", "90"], "cancelled"),
        ("run", ["--timeout-ms", "1000"], "timed_out"),
    ] {
        let f = fixture();
        fs::write(f.path.join("slow"), "").unwrap();
        let id = start(&f, op, "once", &flags);
        if op == "exec" {
            until(|| {
                data(
                    cli(&f)
                        .args(["commands", "show", &id, "--json"])
                        .output()
                        .unwrap(),
                )["state"]
                    == "stalled"
            });
            let cancelled = data(
                cli(&f)
                    .args(["commands", "cancel", &id, "--json"])
                    .output()
                    .unwrap(),
            );
            assert_eq!(cancelled["outcome"], outcome);
            assert_eq!(cancelled["confirmed"]["childExited"], true);
        }
        let events = follow(&f, &id);
        let end = &events.last().unwrap()["payload"];
        assert_eq!(end["outcome"], outcome);
        assert_eq!(end["containerProcess"], "stopped");
        assert_eq!(
            data(submit(&f, op, "once", &flags).output().unwrap())["commandId"],
            id
        );
        single(&f);
    }
}

#[test]
fn remove_a_one_off_only_by_inspected_id_and_matching_labels() {
    let exact = "d".repeat(64);
    for (id, labels, ok) in [
        (&exact, "True web", true),
        (&exact, "True other", false),
        (&exact, "False web", false),
        (&"a".repeat(12), "True web", false),
    ] {
        let f = fixture();
        fs::write(f.path.join("labels"), format!("{id} {labels}\n")).unwrap();
        let job = start(&f, "run", "label", &[]);
        let events = follow(&f, &job);
        let result = &events.last().unwrap()["payload"]["containerProcess"];
        if ok {
            assert_eq!(result, "stopped");
            assert_eq!(
                fs::read_to_string(f.path.join("cleanup")).unwrap(),
                format!("rm --force {exact}\n")
            );
        } else {
            assert_eq!(result, "not_confirmed");
            assert!(!f.path.join("cleanup").exists());
        }
        single(&f);
    }
}

#[test]
fn empty_output_budget_keeps_draining_the_command() {
    let f = fixture();
    fs::write(f.path.join("flood"), "").unwrap();
    let job = start(&f, "exec", "flood", &[]);
    let dir = f.path.join("profile/commands").join(job);
    until(|| {
        fs::read_to_string(dir.join("events.jsonl")).is_ok_and(|s| s.contains("command.ended"))
    });
    assert!(f.path.join("drained").is_file());
    let events = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    assert_eq!(events.matches("command.output_truncated").count(), 1);
    assert!(events.contains(r#""truncated":true"#));
    assert_eq!(
        fs::metadata(dir.join("stdout")).unwrap().len(),
        8 * 1024 * 1024
    );
    single(&f);
}

#[test]
fn admission_counts_live_jobs_but_allows_reading_an_existing_key() {
    let f = fixture();
    let hold = f.path.join("hold");
    fs::write(&hold, "").unwrap();
    let mut jobs = Vec::new();
    for key in ["a", "b", "c", "d"] {
        jobs.push(start(&f, "exec", key, &["--timeout-ms", "10000"]));
    }
    let duplicate = submit(&f, "exec", "c", &["--timeout-ms", "10000"])
        .output()
        .unwrap();
    let full = submit(&f, "run", "e", &[]).output().unwrap();
    fs::remove_file(hold).unwrap();
    for id in &jobs {
        follow(&f, id);
    }
    assert_eq!(data(duplicate)["commandId"], jobs[2]);
    refused(full, "E_ADMISSION_LIMIT");
    let last = start(&f, "run", "e", &[]);
    follow(&f, &last);
    assert_eq!(
        fs::read_to_string(f.path.join("starts"))
            .unwrap()
            .lines()
            .count(),
        5
    );
}
