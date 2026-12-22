//! A service list and its advisory must refer to the same Compose instance.
//! Only the fixture's Docker client and compatibility marker are reachable.
mod common;
#[path = "common/repository.rs"]
mod repository;
use common::Fixture;
use repository::git;
use serde_json::{Value, json};
use std::{
    fs,
    process::Command,
    time::{Duration, UNIX_EPOCH},
};

const LIST: &str = r#"[{"Service":"worker","State":"RUNNING"},{"Service":"api","State":"running"},{"Service":"api","State":"Running"},{"Service":"job","State":"exited"}]"#;
const BASE: &str = "version: 1
secretsprovider: project_key
values:
  global:
    COMMON: common
  api:
    ROLE: canary-api
  worker:
    ROLE: canary-worker
";
// Produced by computeComposeEnvFingerprint for this fixture's two services.
const API: &str = "25091c1e8ea855b63c1db116a3fad0ea68b57379df6655d15df403fb2886479e";
const WORKER: &str = "f32a888efb9eb82e51fa6cb69bbda2397d20f434a6cd1f389601d40696fbe374";
const STATE: &str = ".hack/.internal/runtime-state.json";
const FILE: &str = ".hack/hack.env.default.yaml";

fn setup() -> Fixture {
    let f = Fixture::new();
    fs::create_dir(f.path.join(".hack/.internal")).unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: shop\nservices:\n  api:\n    image: scratch\n  worker:\n    image: scratch\n",
    )
    .unwrap();
    fs::write(f.path.join(FILE), BASE).unwrap();
    fs::write(f.path.join("rows"), LIST).unwrap();
    f.script(
        "docker",
        r#"
case "$1" in
    info) echo info >> "$HOME/inventory";echo fixture-daemon;exit 0;;
    ps|volume) echo "$1" >> "$HOME/inventory";exit 0;;
esac
echo "$*" >> "$HOME/calls"
test "$PWD" = "$HOME/.hack"
test "$COMMON" = ambient
test -z "${ROLE+x}${HACK_ENV_SECRET_KEY+x}"
case "$*" in
    "compose "*" ps --all --format json") ;;
    *) exit 88 ;;
esac
if test -e "$HOME/replace"; then /bin/mv "$HOME/replace" .internal/runtime-state.json; fi
if test -e "$HOME/edit"; then /bin/mv "$HOME/edit" hack.env.default.yaml; fi
/bin/cat "$HOME/rows""#,
    );
    f.script(
        "hack-cli-compat",
        r#"echo compat >> "$HOME/calls"; exit 42"#,
    );
    f
}

fn entry(services: Value) -> Value {
    json!({"composeProject":"shop","updatedAt":"2000-01-01T00:00:00.000Z",
        "envName":null,"envFingerprint":{"version":1, "salt":"12".repeat(16),"services":services}})
}

fn save(f: &Fixture, rows: Value) {
    fs::write(f.path.join(STATE), json!({"entries":rows}).to_string()).unwrap();
}

fn ps(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.env("PATH", &f.path)
        .env("HACK_HOME", f.path.join("state"))
        .env("COMMON", "ambient")
        .env("HACK_ENV_SECRET_KEY", "SYNTHETIC")
        .arg("ps");
    cmd
}

fn read(f: &Fixture, extra: &[&str]) -> Value {
    read_ps(f, &mut ps(f), extra)
}
fn read_ps(f: &Fixture, cmd: &mut Command, extra: &[&str]) -> Value {
    let calls = f.path.join("calls");
    fs::write(&calls, "").unwrap();
    let out = cmd.arg("--json").args(extra).output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    let args = fs::read_to_string(calls).unwrap();
    assert_eq!(args.lines().count(), 1, "{args}");
    assert!(args.starts_with("compose "));
    let text = String::from_utf8(out.stdout).unwrap();
    for omit in [
        "canary",
        "COMMON",
        "ROLE",
        "SYNTHETIC",
        "envFingerprint",
        API,
        WORKER,
    ] {
        assert!(!text.contains(omit));
    }
    serde_json::from_str(&text).unwrap()
}

fn fresh() -> Value {
    json!({"stale":false,"reason":null,"staleServices":[],"modifiedSources":[],
           "applyCommand":null,"envName":null})
}

#[test]
fn verified_values_beat_newer_comments_and_the_current_project_default() {
    let f = setup();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"dashboard","env":{"defaultOverlay":"qa"}}"#,
    )
    .unwrap();
    fs::write(f.path.join(".hack/hack.env.qa.yaml"),
        "version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n  global:\n    COMMON: another\n").unwrap();
    fs::write(f.path.join(FILE), format!("{BASE}# comment only\n")).unwrap();
    save(
        &f,
        json!([entry(
            json!({"api":API,"worker":WORKER,"job":"0".repeat(64)})
        )]),
    );
    let before = fs::read(f.path.join(STATE)).unwrap();
    assert_eq!(read(&f, &[])["env"], fresh());
    assert_eq!(fs::read(f.path.join(STATE)).unwrap(), before);
    assert_eq!(
        fs::read_dir(f.path.join(".hack/.internal"))
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn exact_branch_overlay_and_one_changed_service_survive_replica_deduplication() {
    let f = setup();
    let path = "Dev's Copy";
    fs::create_dir(f.path.join(path)).unwrap();
    fs::write(f.path.join(".hack/hack.env.qa.yaml"),
        "version: 1\nenvironment: qa\nsecretsprovider: project_key\nvalues:\n  api:\n    ROLE: different\n").unwrap();
    let mut selected = entry(json!({"api":API,"worker":WORKER}));
    selected["composeProject"] = json!("shop--ticket-fix");
    selected["envName"] = json!("qa");
    let mut other = entry(json!({}));
    other["launchBranch"] = json!("ticket-fix");
    other["updatedAt"] = json!("2100-01-01T00:00:00Z");
    save(&f, json!([other, selected]));
    let args = ["--branch", "Ticket/Fix", "--path", path];
    let doc = read(&f, &args);
    let hint = r"hack env apply --path 'Dev'\''s Copy' --branch ticket-fix --env qa --service api";
    assert_eq!(doc["composeProject"], "shop--ticket-fix");
    assert_eq!(
        doc["env"],
        json!({"stale":true,"reason":"fingerprint_changed",
        "staleServices":["api"],"modifiedSources":[FILE,".hack/hack.env.qa.yaml"],
        "applyCommand":hint,"envName":"qa"})
    );
    assert!(
        fs::read_to_string(f.path.join("calls"))
            .unwrap()
            .starts_with("compose -p shop--ticket-fix ")
    );
    let out = ps(&f).args(args).output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.ends_with(&format!(
            "env changed since this instance started (api). apply with: {hint}\n"
        )),
        "{text}"
    );
    assert!(!text.contains("canary"));
}

#[test]
fn invalid_fingerprint_names_cannot_become_refresh_targets() {
    let f = setup();
    for name in ["_api", "bad\nservice", &"x".repeat(129)] {
        fs::write(
            f.path.join("rows"),
            json!([
                {"Service": name, "State": "running"},
                {"Service": "worker", "State": "running"}
            ])
            .to_string(),
        )
        .unwrap();
        // Both parsers discard the entire invalid record, including worker.
        save(
            &f,
            json!([entry(
                json!({(name): "0".repeat(64), "worker": "0".repeat(64)})
            )]),
        );
        let env = read(&f, &[])["env"].clone();
        assert_eq!(env["reason"], "sources_modified");
        assert_eq!(env["staleServices"], json!([]));
        assert_eq!(env["applyCommand"], "hack env apply");

        // A valid worker fingerprint still targets the worker, even when
        // the other running service cannot participate in comparisons.
        save(&f, json!([entry(json!({"worker": "0".repeat(64)}))]));
        let env = read(&f, &[])["env"].clone();
        assert_eq!(env["staleServices"], json!(["worker"]));
        assert_eq!(env["applyCommand"], "hack env apply --service worker");
    }
}

#[test]
fn one_service_with_replicas_and_global_edits_refresh_the_whole_copy() {
    let f = setup();
    save(&f, json!([entry(json!({"api":API,"worker":WORKER}))]));
    fs::write(
        f.path.join(FILE),
        BASE.replace("COMMON: common", "COMMON: new"),
    )
    .unwrap();
    let env = &read(&f, &[])["env"];
    assert_eq!(env["staleServices"], json!(["api", "worker"]));
    assert_eq!(env["applyCommand"], "hack env apply");
    fs::write(
        f.path.join("rows"),
        r#"[{"Service":"api","State":"running"},{"Service":"api","State":"running"}]"#,
    )
    .unwrap();
    let env = &read(&f, &[])["env"];
    assert_eq!(env["staleServices"], json!(["api"]));
    assert_eq!(env["applyCommand"], "hack env apply");
}

#[test]
fn timestamps_only_count_when_a_comparison_is_missing_and_strictly_after_one_ms() {
    let f = setup();
    let layer = fs::File::open(f.path.join(FILE)).unwrap();
    let start = UNIX_EPOCH + Duration::from_secs(946684800);
    let set = |ms| {
        layer
            .set_modified(start + Duration::from_millis(ms))
            .unwrap()
    };
    for services in [
        json!({"api":API}),
        json!({"worker":"malformed"}),
        Value::Null,
    ] {
        save(&f, json!([entry(services)]));
        set(1);
        assert_eq!(read(&f, &[])["env"], fresh());
        set(2);
        assert_eq!(
            read(&f, &[])["env"],
            json!({"stale":true,"reason":"sources_modified",
            "staleServices":[],"modifiedSources":[FILE],"applyCommand":"hack env apply","envName":null})
        );
    }
    set(0);
    save(&f, json!([entry(json!({"api":"0".repeat(64)}))]));
    let status = read(&f, &[]);
    assert_eq!(status["env"]["reason"], "fingerprint_changed");
    assert_eq!(status["env"]["modifiedSources"], json!([]));
}

#[test]
fn legacy_names_only_and_registered_project_selection_are_preserved() {
    let f = setup();
    fs::remove_file(f.path.join(FILE)).unwrap();
    for file in [".env", ".env.qa", ".env.other", "hack.env.json"] {
        fs::write(f.path.join(".hack").join(file), "canary").unwrap();
    }
    fs::create_dir(f.path.join("state")).unwrap();
    fs::write(
        f.path.join("state/projects.json"),
        json!({"version":1,"projects":[
            {"id":"selected","name":"My App","repoRoot":f.path,"projectDirName":".hack",
                "projectDir":f.path.join(".hack"),"createdAt":"2000-01-01T00:00:00Z"},
            {"id":"selected","name":"My App","repoRoot":f.path,"projectDirName":".hack"}
        ]})
        .to_string(),
    )
    .unwrap();
    save(
        &f,
        json!([{"composeProject":"shop","envName":"qa","updatedAt":"2000-01-01T00:00:00Z"}]),
    );
    let doc = read(&f, &["--project", "My App"]);
    assert_eq!(
        doc["env"]["modifiedSources"],
        json!([".hack/.env", ".hack/.env.qa", ".hack/hack.env.json"])
    );
    assert_eq!(
        doc["env"]["applyCommand"],
        "hack env apply --project 'My App' --env qa"
    );
}

#[test]
fn missing_or_replaced_launch_never_attaches_advice_to_another_listing() {
    let f = setup();
    assert!(read(&f, &[]).get("env").is_none());
    save(
        &f,
        json!([{"composeProject":"shop--elsewhere","updatedAt":"2000-01-01T00:00:00Z"}]),
    );
    assert!(read(&f, &[]).get("env").is_none());
    save(&f, json!([entry(json!({"api":API,"worker":WORKER}))]));
    fs::write(f.path.join("rows"), r#"{"Service":"api","State":"exited"}"#).unwrap();
    assert!(read(&f, &[]).get("env").is_none());
    fs::write(f.path.join("rows"), LIST).unwrap();
    fs::write(
        f.path.join("edit"),
        BASE.replace("canary-worker", "updated"),
    )
    .unwrap();
    assert_eq!(read(&f, &[])["env"]["staleServices"], json!(["worker"]));
    fs::write(
        f.path.join("replace"),
        json!({"entries":[entry(json!({}))]}).to_string(),
    )
    .unwrap();
    let changed = read(&f, &[]);
    assert!(changed.get("env").is_none());
    assert_eq!(changed["items"].as_array().unwrap().len(), 4);
}

#[test]
fn incomplete_registry_rows_cannot_select_a_checkout() {
    let f = setup();
    fs::create_dir(f.path.join("state")).unwrap();
    let valid = json!({"id":"demo","name":"demo","repoRoot":f.path,"projectDirName":".hack",
        "projectDir":f.path.join(".hack"),"createdAt":"2000-01-01T00:00:00Z"});
    for missing in [
        "id",
        "projectDir",
        "createdAt",
        "projectDirName",
        "repoRoot",
    ] {
        let mut incomplete = valid.clone();
        incomplete.as_object_mut().unwrap().remove(missing);
        fs::write(
            f.path.join("state/projects.json"),
            json!({"version":1,"projects":[incomplete]}).to_string(),
        )
        .unwrap();
        let out = ps(&f)
            .args(["--json", "--project", "demo"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{missing}");
        assert!(out.stderr.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap(),
            json!({"ok":false,"error":{"code":"E_PROJECT_NOT_FOUND","message":"The selected project is not registered."}})
        );
    }
    assert!(!f.path.join("calls").exists());
}

#[test]
fn linked_status_limits_primary_sources_to_generic_labels() {
    let f = setup();
    let primary = &f.path;
    let linked = primary.join("linked");
    git(primary, &["init", "-q", "-b", "main"]);
    git(
        primary,
        &[
            "add",
            FILE,
            ".hack/hack.config.json",
            ".hack/docker-compose.yml",
        ],
    );
    git(primary, &["commit", "-qm", "fixture"]);
    git(
        primary,
        &["worktree", "add", "-q", "-b", "feature/copy", "linked"],
    );
    let file = linked.join(STATE);
    fs::create_dir(file.parent().unwrap()).unwrap();
    let mut row = entry(json!({}));
    row["composeProject"] = json!("shop--feature-copy");
    fs::write(&file, json!({"entries":[row]}).to_string()).unwrap();
    fs::write(linked.join("rows"), LIST).unwrap();
    // An empty placeholder has metadata and cannot contain a key.
    let key = hack_runtime_core::project::env_key_filename();
    fs::write(primary.join(".git").join(key), []).unwrap();
    fs::write(primary.join(".hack").join(key), []).unwrap();
    let out = ps(&f)
        .current_dir(&linked)
        .env("HOME", &linked)
        .env("PATH", format!("{}:/usr/bin:/bin", primary.display()))
        .arg("--json")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["composeProject"], "shop--feature-copy");
    assert_eq!(
        doc["env"]["applyCommand"],
        "hack env apply --branch feature-copy"
    );
    assert_eq!(
        doc["env"]["modifiedSources"],
        json!([
            FILE,
            "primary checkout env key",
            "primary checkout env overlay",
            "shared env key"
        ])
    );
    assert!(!doc.to_string().contains(primary.to_str().unwrap()));
    // Even whitespace requires the full key resolver to identify the
    // winning label. Defer without a second Docker call or partial output.
    fs::write(primary.join(".git").join(key), b" ").unwrap();
    let transfer = ps(&f)
        .current_dir(&linked)
        .env("HOME", &linked)
        .env("PATH", format!("{}:/usr/bin:/bin", primary.display()))
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(transfer.status.code(), Some(42));
    assert!(transfer.stdout.is_empty() && transfer.stderr.is_empty());
    let calls = fs::read_to_string(linked.join("calls")).unwrap();
    assert_eq!(calls.lines().last(), Some("compat"));
    assert_eq!(calls.lines().count(), 2);
}

#[test]
fn empty_root_key_is_absent_and_redirected_key_metadata_defers_before_listing() {
    use std::os::unix::fs::symlink;
    let f = setup();
    save(&f, json!([entry(json!({}))]));
    let name = hack_runtime_core::project::env_key_filename();
    let local = f.path.join(name);
    fs::write(&local, []).unwrap();
    assert_eq!(read(&f, &[])["env"]["modifiedSources"], json!([FILE]));
    symlink(&local, f.path.join(".hack").join(name)).unwrap();
    let out = ps(&f).arg("--json").output().unwrap();
    assert_eq!(out.status.code(), Some(42));
    assert_eq!(
        fs::read_to_string(f.path.join("calls"))
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[test]
fn unresolved_values_use_the_source_clock_without_claiming_a_service_changed() {
    let f = setup();
    save(&f, json!([entry(json!({"api":API}))]));
    for contents in [
        BASE.replace("canary-api", "{secure: fixture}"),
        BASE.replace("  api:", "  missing:"),
    ] {
        fs::write(f.path.join(FILE), contents).unwrap();
        // Once Compose is selected, an unreadable value makes the advisory
        // use source timestamps. Automatic inventory cannot select an engine
        // from an unreadable layer and has a separate differential test.
        let doc = read_ps(
            &f,
            ps(&f).env("HACK_RUNTIME_BACKEND", "compose"),
            &["--path", f.path.to_str().unwrap()],
        );
        assert_eq!(doc["composeProject"], "shop");
        assert_eq!(doc["env"]["stale"], true);
        assert_eq!(doc["env"]["reason"], "sources_modified");
        assert_eq!(doc["env"]["staleServices"], json!([]));
        assert!(
            !doc["env"]["applyCommand"]
                .as_str()
                .unwrap()
                .contains("--service")
        );
    }
}

#[test]
fn status_matches_env_and_route_advice_to_the_running_copy() {
    let f = setup();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"shop","dev_host":"shop.hack"}"#,
    )
    .unwrap();
    fs::write(f.path.join(FILE), BASE.replace("canary-api", "changed")).unwrap();
    save(&f, json!([entry(json!({"api":API,"worker":WORKER}))]));
    let mut base = String::new();
    let mut details = vec![];
    for (index, service) in ["api", "worker", "api"].iter().enumerate() {
        let id = format!("{index:064x}");
        base.push_str(&format!("{}\n",json!({"ID":id,"State":"running","Status":"Up","Names":service,"Ports":"127.0.0.1:8956->9000/tcp"})));
        details.push(json!({"Id":id,"Config":{"Image":"scratch","Labels":{"com.docker.compose.project":"shop","com.docker.compose.service":service,"com.docker.compose.project.working_dir":f.path.join(".hack")}},"State":{"Status":"running","StartedAt":"2026-01-01T00:00:00Z","ExitCode":0}}));
    }
    fs::write(f.path.join("snapshot"), base).unwrap();
    fs::write(
        f.path.join("details"),
        serde_json::to_vec(&details).unwrap(),
    )
    .unwrap();
    f.script(
        "docker",
        r#"
test -z "${ROLE+x}${HACK_ENV_SECRET_KEY+x}"
case "$*" in
"info "*) echo 'Docker Engine';;
"ps -a "*) /bin/cat "$HOME/snapshot";;
"ps -q "*) exit 0;;
"inspect "*) /bin/cat "$HOME/details";;
*) exit 1;;
esac"#,
    );
    f.script("getent", "exit 2");
    let out = f
        .cmd()
        .env("PATH", &f.path)
        .env("HACK_HOME", f.path.join("state"))
        .env("HACK_RUNTIME_BACKEND", "compose")
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("canary-worker") && !text.contains("canary-api"));
    let obj: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(obj["engine_source"], "environment");
    let row = &obj["projects"][0];
    assert_eq!(row["env_freshness"]["stale_services"], json!(["api"]));
    assert_eq!(
        row["env_freshness"]["apply_command"],
        "hack env apply --service api"
    );
    assert_eq!(row["routes"][0]["serving"], true);
    #[cfg(target_os = "linux")]
    assert_eq!(row["routes"][0]["loopback_url"], "http://127.0.0.1:8956");
    assert!(!f.path.join("calls").exists());
}

// Refreshing this Compose instance through a candidate must not silently
// switch to a stable binary on PATH or to another engine.
#[test]
fn candidate_hints_name_the_active_launcher_and_compose_backend() {
    let f = setup();
    save(
        &f,
        json!([entry(json!({"api":"0".repeat(64),"worker":WORKER}))]),
    );
    for (entrypoint, launcher) in [
        ("hack-next", "~/.hack-next/bin/hack-next"),
        ("hack-v5", "hack-v5"),
    ] {
        let out = ps(&f)
            .env("HACK_CANDIDATE_ENTRYPOINT", entrypoint)
            .env("HACK_RUNTIME_BACKEND", "compose")
            .arg("--json")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let value: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            value["env"]["applyCommand"],
            format!("HACK_RUNTIME_BACKEND=compose {launcher} env apply --service api")
        );
    }
}
