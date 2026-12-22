//! Public history contract, without a compatibility executable.
mod common;
use common::Fixture;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

fn entry(project: Option<&str>, ms: u64) -> Value {
    json!({"v":1,"ts":"2026-01-02T03:04:05.000Z","project":project,"branch":"feature-a",
        "action":"down","origin":"cli","outcome":"ok","failed_services":[],"duration_ms":ms})
}

fn write(path: &Path, entries: &[Value]) {
    let lines = entries.iter().map(|v| format!("{v}\n")).collect::<String>();
    fs::write(path, lines).unwrap();
}

fn activity(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.env("PATH", &f.path).arg("activity");
    cmd
}

fn read(cmd: &mut Command) -> Value {
    let out = cmd.arg("--json").output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["data"]["version"], 1);
    assert_eq!(doc["data"]["schema"], "hack.activity.v1");
    doc["data"]["entries"].clone()
}

#[test]
fn generations_filter_aliases_drop_unknown_fields_and_skip_torn_lines() {
    let f = Fixture::new();
    let dir = f.path.join(".hack");
    let file = dir.join("activity.jsonl");
    let log = activity(&f).output().unwrap();
    assert!(log.status.success() && log.stderr.is_empty());
    assert_eq!(log.stdout, b"No activity recorded yet.\n");
    assert!(!file.exists());
    let base = entry(Some("My_App"), 1750);
    let mut latest = entry(Some("my-app"), 1250);
    latest["outcome"] = json!("failed");
    latest["backend"] = json!("native");
    latest["phase"] = json!("up.before:prepare");
    latest["error_code"] = json!("E_LIFECYCLE_FAILED");
    latest["failed_services"] = json!(["api", "jobs"]);
    latest["future"] = json!("do-not-render");
    write(
        &dir.join("activity.jsonl.1"),
        &[entry(None, 100), base.clone()],
    );
    let mut torn = String::new();
    for (k, v) in [
        ("project", json!("/do-not-render")),
        ("branch", json!("name=value")),
        ("v", json!(2)),
        ("error_code", json!("E_NOT_REAL")),
        ("failed_services", json!(["/tmp/x"])),
        ("phase", json!(".not-plain")),
        ("duration_ms", json!(-1)),
        ("origin", json!("invalid")),
    ] {
        let mut invalid = latest.clone();
        invalid[k] = v;
        torn += &format!("{invalid}\n");
    }
    fs::write(
        &file,
        format!(
            "{latest}\nnot-json\n{torn}{}\n{latest}",
            entry(Some("other"), 500)
        ),
    )
    .unwrap();
    let all = read(&mut activity(&f));
    assert_eq!(all.as_array().unwrap().len(), 4);
    assert_eq!(all[0]["project"], "other");
    assert_eq!(all[1]["duration_ms"], 1250);
    assert_eq!(all[2]["backend"], Value::Null);
    assert!(all[2].get("backend").is_some());
    assert!(!all.to_string().contains("do-not-render"));
    let selected = read(activity(&f).args(["--project", "My / App", "--limit", "1"]));
    assert_eq!(selected, json!([all[1]]));
    assert_eq!(read(activity(&f).arg("--project=---")), json!([]));
    let text = activity(&f).args(["--project", "my_app"]).output().unwrap();
    assert_eq!(
        String::from_utf8(text.stdout).unwrap(),
        concat!(
            "2026-01-02T03:04:05.000Z  down     failed       cli        native   1.3s  my-app (feature-a)  error: E_LIFECYCLE_FAILED  phase: up.before:prepare  failed: api, jobs\n",
            "2026-01-02T03:04:05.000Z  down     ok           cli        -        1.8s  My_App (feature-a)\n"
        )
    );
    f.script("hack-cli-compat", "exit 23");
    let ambiguous = activity(&f).args(["--project", "---"]).output().unwrap();
    assert_eq!(ambiguous.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&ambiguous.stderr)
            .contains("Option '--project' argument is ambiguous.")
    );
    assert!(ambiguous.stdout.starts_with(b"hack activity "));
    let first = dir.join("activity.jsonl.1");
    fs::remove_file(&file).unwrap();
    fs::hard_link(&first, &file).unwrap();
    assert_eq!(read(&mut activity(&f)).as_array().unwrap().len(), 2);
}

#[test]
fn unsafe_generations_refuse_even_if_the_first_record_satisfies_the_limit() {
    let f = Fixture::new();
    let log = f.path.join(".hack/activity.jsonl");
    write(&log, &[entry(None, 123)]);
    let kept = log.with_added_extension("1");
    symlink(&log, &kept).unwrap();
    for invalid in ["0", "01", "10001", "1.5", "x=value"] {
        let bad = activity(&f)
            .args(["--json", "--limit", invalid])
            .output()
            .unwrap();
        assert_eq!(bad.status.code(), Some(1));
        assert_eq!(
            serde_json::from_slice::<Value>(&bad.stdout).unwrap()["error"]["code"],
            "E_USAGE"
        );
        assert!(!String::from_utf8(bad.stdout).unwrap().contains("x=value"));
    }
    for _ in 0..2 {
        let bad = activity(&f)
            .args(["--json", "--limit", "1"])
            .output()
            .unwrap();
        assert_eq!(bad.status.code(), Some(1));
        assert_eq!(
            serde_json::from_slice::<Value>(&bad.stdout).unwrap()["error"]["code"],
            "E_PATH_CONFLICT"
        );
        let plain = activity(&f).output().unwrap();
        assert!(plain.stdout.is_empty());
        assert_eq!(plain.stderr,b"Cannot read the activity log (it is not this user's regular file, or it could not be read).\n");
        if kept.is_symlink() {
            fs::remove_file(&kept).unwrap();
            fs::create_dir(&kept).unwrap();
        }
    }
}

#[test]
fn candidate_reads_private_history_even_with_an_explicit_global_config() {
    let f = Fixture::new();
    write(
        &f.path.join(".hack/activity.jsonl"),
        &[entry(Some("ordinary"), 0)],
    );
    let managed = f.path.join("managed");
    fs::create_dir(&managed).unwrap();
    write(
        &managed.join("activity.jsonl"),
        &[entry(Some("selected"), 0)],
    );
    let row = read(
        activity(&f)
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "1")
            .env("HACK_GLOBAL_CONFIG_PATH", f.path.join(".hack/config.json"))
            .env("HACK_CANDIDATE_CLI_HOME", &managed)
            .env("HACK_CANDIDATE_NATIVE_HOME", managed.join("runtime"))
            .env("HACK_NATIVE_BINARY", managed.join("runtime-helper")),
    );
    assert_eq!(row[0]["project"], "selected");
}

#[test]
fn a_historical_timestamp_passes_the_whole_read_to_the_existing_date_parser() {
    let f = Fixture::new();
    let mut legacy = entry(Some("legacy"), 10);
    legacy["ts"] = json!("Tue, 01 Jan 2019 00:00:00 GMT");
    write(
        &f.path.join(".hack/activity.jsonl"),
        &[legacy, entry(Some("newer"), 11)],
    );
    f.script("hack-cli-compat", "echo handed-over >> called; exit 23");
    let cli = activity(&f).arg("--json").output().unwrap();
    assert_eq!(cli.status.code(), Some(23));
    assert!(cli.stdout.is_empty());
    assert_eq!(
        read(activity(&f).args(["--limit", "1"]))[0]["project"],
        "newer"
    );
    assert_eq!(
        fs::read_to_string(f.path.join("called")).unwrap(),
        "handed-over\n"
    );
}
