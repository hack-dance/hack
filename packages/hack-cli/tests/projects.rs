//! Only the inert clients in this fixture may run. An engine call leaves
//! a witness even if a later step swallows its exit status.
mod common;
#[path = "projects/linked.rs"]
mod linked;
#[path = "common/repository.rs"]
mod repository;
use common::Fixture;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn record(root: &Path, name: &str) -> Value {
    json!({"name":name,"id":format!("id-{name}"),"repoRoot":root,
        "projectDirName":".hack","projectDir":root.join(".hack"),
        "createdAt":"2026-01-01T00:00:00Z"})
}

fn fixture() -> Fixture {
    let f = Fixture::new();
    f.script("tmux",r#"
test "$1" = list-sessions
test -z "${HACK_ENV_SECRET_KEY+x}${HACK_AUTOSTART_LOGIN+x}${HACK_CANDIDATE_DEFAULT+x}"
echo queried >> mux-calls
printf 'outside\t1\t/somewhere\t2\t123\nexternal\t0\t%s/src\t1\t125\ndemo--2\t1\t%s\t2\t126\n' "$HOME" "$HOME"
"#);
    for tool in ["docker", "hackd", "hack-runtime-core", "hack-native", "git"] {
        f.script(tool, "echo unexpected >> engine-calls;exit 57");
    }
    f
}

fn invoke(f: &Fixture) -> Command {
    let mut cmd = f.cmd();
    cmd.env("PATH", &f.path)
        .env("HACK_ENV_SECRET_KEY", "")
        .env("HACK_AUTOSTART_LOGIN", "1")
        .args(["projects", "--observe", "--json"]);
    cmd
}

fn read(cmd: &mut Command) -> Value {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty());
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["ok"], true);
    let data = &result["data"];
    assert_eq!(data["observe"], true);
    assert_eq!(data["schema"], "hack.projects.observe.v1");
    assert_eq!(data["runtime_requested"], false);
    assert_eq!(data["runtime_ok"], false);
    assert!(data["runtime_checked_at"].is_null());
    assert!(data["runtime_error"].is_null());
    data.clone()
}

#[test]
fn offline_views_leave_registry_and_engine_untouched() {
    let f = fixture();
    let registry = f.path.join(".hack/projects.json");
    assert_eq!(read(&mut invoke(&f))["projects"], json!([]));
    assert!(!registry.exists());
    let native = f.path.join("native");
    fs::create_dir_all(native.join(".hack")).unwrap();
    fs::write(native.join(".hack/hack.config.json"),r#"{"schema_version":1,"runtime":{"engine":"native"},"services":{"api":{},"db":{}},"jobs":{"setup":{}}}"#).unwrap();
    fs::write(f.path.join(".hack/docker-compose.yml"),"name: '-Demo_1'\nservices:\n  web:\n    labels: {caddy: 'web.test, second.test'}\n  app:\n    labels: ['caddy=app.test']\n").unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"name":"demo","dev_host":"dev.test"}"#,
    )
    .unwrap();
    let data=serde_json::to_vec(&json!({"version":1,"projects":[
        {"name":"partial"}, record(&native,"native"),record(&f.path.join("gone"),"gone"),record(&f.path,"Demo")
    ]})).unwrap();
    fs::write(&registry, &data).unwrap();
    let before = registry.metadata().unwrap().modified().unwrap();
    let full = read(invoke(&f).args(["--all", "--include-global"]));
    assert_eq!(full["include_global"], true);
    assert_eq!(full["include_unregistered"], true);
    let rows = full["projects"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let d = &rows[0];
    assert_eq!(d["name"], "demo");
    assert_eq!(d["compose_project"], "demo_1");
    assert_eq!(d["defined_services"], json!(["app", "web"]));
    assert_eq!(
        d["service_hosts"],
        json!({"web":["web.test","second.test"],"app":["app.test"]})
    );
    assert_eq!(d["open_url"], "https://dev.test");
    assert_eq!(d["sessions"][0]["name"], "demo--2");
    assert_eq!(d["sessions"][0]["source"], "hack");
    assert_eq!(d["sessions"][1]["source"], "external");
    assert_eq!(d["sessions"][1]["created_at"], 125);
    assert_eq!(rows[1]["status"], "missing");
    assert_eq!(rows[1]["backend"], "unknown");
    assert_eq!(rows[2]["engine_source"], "project");
    assert_eq!(rows[2]["state_reason"], "native-observer-required");
    assert_eq!(rows[2]["defined_services"], json!(["api", "db"]));
    assert!(rows[2]["compose_project"].is_null());
    for row in rows {
        assert_eq!(row["state"], "unknown");
        assert!(row["provider"].is_null());
        for s in row["services"].as_array().unwrap() {
            assert!(s["ready"].is_null());
            assert_eq!(s["state"], "unknown");
        }
    }
    let summary = read(invoke(&f).args(["--summary", "--project", "dEMo"]));
    assert_eq!(summary["filter"], "demo");
    assert_eq!(summary["detail_level"], "summary");
    assert_eq!(summary["projects"].as_array().unwrap().len(), 1);
    assert_eq!(summary["projects"][0]["defined_service_count"], 2);
    assert_eq!(summary["projects"][0]["session_count"], 2);
    assert!(summary["projects"][0].get("sessions").is_none());
    assert_eq!(fs::read(&registry).unwrap(), data);
    assert_eq!(registry.metadata().unwrap().modified().unwrap(), before);
    assert!(!f.path.join("engine-calls").exists());
    assert_eq!(
        fs::read_to_string(f.path.join("mux-calls"))
            .unwrap()
            .lines()
            .count(),
        3
    );
}

#[test]
fn candidate_and_override_registries_preserve_only_public_fields() {
    let f = fixture();
    let isolated = f.path.join("isolated");
    fs::create_dir(&isolated).unwrap();
    fs::write(
        f.path.join(".hack/docker-compose.yml"),
        "name: ''\nservices: {}\n",
    )
    .unwrap();
    let mut project = record(&f.path, "picked");
    project["autostart"] = json!({"branch":null,"paused":false,"lastAttemptBootId":"attempt-id-only","lastResult":{"status":"failed","reason":"test","at":"2026-01-01T00:00:00Z","private":"extra-field"}});
    let mut invalid = record(&f.path.join("other"), "second");
    invalid["autostart"] = json!({"future":"newer-value"});
    let content = json!({"version":1,"projects":[project,invalid],"autostartGlobal":{"paused":false,"loginRun":{
      "bootId":"boot-id-only","runId":"run-id-only","inProgress":true,"waitingForEngine":false,
      "startedAt":"2026-01-01T00:00:00.000Z","pending":["id-picked"],"started":[],"failed":[]
    }}});
    fs::write(
        isolated.join("projects.json"),
        serde_json::to_vec(&content).unwrap(),
    )
    .unwrap();
    let alternate = read(invoke(&f).env("HACK_GLOBAL_CONFIG_PATH", isolated.join("selected.json")));
    let selected = &alternate["projects"][0];
    assert_eq!(selected["engine_source"], "default");
    assert_eq!(selected["autostart"]["state"], "starting");
    assert_eq!(selected["autostart"]["last_result"]["reason"], "test");
    assert_eq!(selected["compose_project_unresolved"], true);
    assert!(selected["compose_project"].is_null());
    assert_eq!(
        alternate["projects"][1]["autostart"]["state"],
        "needs_attention"
    );
    for hidden in [
        "attempt-id-only",
        "boot-id-only",
        "run-id-only",
        "extra-field",
        "newer-value",
    ] {
        assert!(!alternate.to_string().contains(hidden));
    }
    let managed = read(
        invoke(&f)
            .env("HACK_CANDIDATE_ENTRYPOINT", "1")
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_CLI_HOME", &isolated)
            .env("HACK_CANDIDATE_NATIVE_HOME", isolated.join("native"))
            .env("HACK_NATIVE_BINARY", isolated.join("tool")),
    );
    assert_eq!(managed["projects"][0]["engine_source"], "environment");
    assert_eq!(managed["projects"][0]["backend"], "native");
    assert_eq!(managed["autostart_global"]["service_ready"], false);
    assert!(!f.path.join("engine-calls").exists());
}

#[test]
fn selectors_never_reflect_invalid_values_and_ambiguous_inputs_defer_before_tmux() {
    let f = fixture();
    let result = invoke(&f)
        .args(["--project", "VALUE=wrong"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(doc["error"]["code"], "E_USAGE");
    assert!(!doc.to_string().contains("wrong"));
    assert!(!f.path.join("mux-calls").exists());
    let summary = read(invoke(&f).args(["--project", "Unknown_Alias"]));
    assert_eq!(summary["filter_redacted"], true);
    assert!(summary["filter"].is_null() && !summary.to_string().contains("unknown-alias"));
    f.script("hack-cli-compat", "exit 23");
    let registry = f.path.join(".hack/projects.json");
    let row = record(&f.path, "demo");
    fs::write(
        &registry,
        serde_json::to_vec(&json!({"version":1,"projects":[row,row]})).unwrap(),
    )
    .unwrap();
    assert_eq!(
        invoke(&f)
            .args(["--project", "demo"])
            .status()
            .unwrap()
            .code(),
        Some(23)
    );
    fs::write(
        &registry,
        serde_json::to_vec(&json!({"version":1,"projects":[row]})).unwrap(),
    )
    .unwrap();
    let invalid = invoke(&f).arg("--meta").output().unwrap();
    assert_eq!(invalid.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&invalid.stdout).unwrap()["error"]["code"],
        "E_USAGE"
    );
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"schema_version":1,"services":{"web":{},"\u0077eb":{}}}"#,
    )
    .unwrap();
    assert_eq!(invoke(&f).status().unwrap().code(), Some(23));
    assert_eq!(
        fs::read_to_string(f.path.join("mux-calls")).unwrap(),
        "queried\n"
    );
    assert!(!f.path.join("engine-calls").exists());
}

#[test]
fn autostart_list_uses_only_saved_intent_in_the_selected_home() {
    let f = fixture();
    let list = || {
        let mut cmd = f.cmd();
        cmd.env("PATH", &f.path).args(["autostart", "list"]);
        cmd
    };
    let empty = list().output().unwrap();
    assert!(empty.status.success() && empty.stderr.is_empty());
    let header = "Project  Branch  Autostart  Last result  Reason\n-------  ------  ---------  -----------  ------\n";
    assert_eq!(empty.stdout, header.as_bytes());
    let mut beta = record(&f.path.join("absent"), "Beta");
    beta["autostart"] = json!({"branch":"demo","lastResult":{"status":"failed","reason":"sample","at":"never","extra":"unlisted"},"lastAttemptBootId":"unlisted","paused":true});
    let mut alpha = record(&f.path, "alpha");
    alpha["autostart"] = json!({"invalid":true});
    let registered = json!({"version":1,"projects":[beta,record(&f.path,"ignored"),alpha],"autostartGlobal":{"paused":true}});
    let file = f.path.join(".hack/projects.json");
    fs::write(&file, serde_json::to_vec(&registered).unwrap()).unwrap();
    let raw = list().arg("--json").output().unwrap();
    assert!(raw.status.success() && raw.stderr.is_empty());
    let doc: Value = serde_json::from_slice(&raw.stdout).unwrap();
    assert_eq!(doc["ok"], true);
    let data = &doc["data"];
    assert_eq!(data["schema"], "hack.autostart.v1");
    assert_eq!(data["autostart_global"]["paused"], true);
    assert_eq!(data["projects"].as_array().unwrap().len(), 2);
    assert_eq!(data["projects"][0]["name"], "alpha");
    assert_eq!(data["projects"][0]["autostart"]["state"], "needs_attention");
    assert_eq!(
        data["projects"][1]["autostart"]["paused_reason"],
        "manual_stop"
    );
    assert!(!doc.to_string().contains("unlisted"));
    let text = String::from_utf8(list().output().unwrap().stdout).unwrap();
    assert!(text.starts_with(
        "\nAlways-on\n  Always-on is paused for all projects. Resume with: hack autostart resume\n"
    ));
    assert!(text.contains("beta     demo    paused"));
    let isolated = f.path.join("elsewhere");
    let private = list()
        .env("HACK_CANDIDATE_ENTRYPOINT", "1")
        .env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_CLI_HOME", &isolated)
        .env("HACK_CANDIDATE_NATIVE_HOME", isolated.join("native"))
        .env("HACK_NATIVE_BINARY", isolated.join("bin"))
        .output()
        .unwrap();
    assert_eq!(private.stdout, header.as_bytes());
    assert!(
        !isolated.exists()
            && !f.path.join("mux-calls").exists()
            && !f.path.join("engine-calls").exists()
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(file).unwrap()).unwrap(),
        registered
    );
}

#[test]
fn a_registry_change_after_the_session_read_cannot_mix_generations_or_replay() {
    let f = fixture();
    f.script("tmux", "echo queried >> mux-calls\nprintf '%s' '{\"version\":1,\"projects\":[]}' > .hack/projects.json");
    f.script("hack-cli-compat", "exit 23");
    let result = invoke(&f).output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(doc["error"]["code"], "E_CONFIG_INVALID");
    assert_eq!(
        fs::read_to_string(f.path.join("mux-calls")).unwrap(),
        "queried\n"
    );
}

#[test]
fn large_observation_honors_a_signal_while_the_reader_is_paused() {
    use std::{
        io::Read,
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };
    let f = fixture();
    let projects: Vec<_> = (0..300)
        .map(|i| record(&f.path.join("missing"), &format!("project-{i}")))
        .collect();
    fs::write(
        f.path.join(".hack/projects.json"),
        serde_json::to_vec(&json!({"version":1,"projects":projects})).unwrap(),
    )
    .unwrap();
    let mut child = invoke(&f).stdout(Stdio::piped()).spawn().unwrap();
    let mut first = [0_u8; 1];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut first)
        .unwrap();
    // SAFETY: an unreaped child of this test still owns its PID.
    let sent = unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > Duration::from_secs(4) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("listing ignored the paused reader");
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(sent, 0);
    assert_eq!(status.code(), Some(143));
    assert_eq!(first[0], b'{');
}

#[test]
fn session_order_respects_case_punctuation_and_accents_after_one_listing() {
    let f = fixture();
    fs::write(
        f.path.join(".hack/projects.json"),
        serde_json::to_vec(&json!({"version":1,"projects":[record(&f.path,"demo")]})).unwrap(),
    )
    .unwrap();
    f.script(
        "tmux",
        r#"
echo queried >> mux-calls
for n in 'z' 'Éclair' 'A' 'éclair' 'a' 'eclair' 'a.z' 'a:z' 'a_z' 'a-z' 'demo--2' ; do
    printf '%s\t1\t%s\t1\t125\n' "$n" "$HOME"
done
"#,
    );
    let view = read(&mut invoke(&f));
    let names: Vec<_> = view["projects"][0]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "demo--2", "a", "A", "a_z", "a-z", "a:z", "a.z", "eclair", "éclair", "Éclair", "z"
        ]
    );
    assert_eq!(
        fs::read_to_string(f.path.join("mux-calls")).unwrap(),
        "queried\n"
    );
}

fn policy(f: &Fixture, args: &[&str]) -> Value {
    let out = f
        .cmd()
        .arg("autostart")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
    assert_eq!(value["ok"], out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    let text = String::from_utf8(out.stdout).unwrap();
    for internal in ["private-attempt", "private-run", "private-boot"] {
        assert!(!text.contains(internal));
    }
    assert!(!f.path.join("engine-calls").exists());
    assert!(!f.path.join(".hack/projects.json.lock").exists());
    value
}

#[test]
fn manual_policy_changes_preserve_login_claim_and_never_control_the_engine() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    let path = f.path.join(".hack/projects.json");
    let mut row = record(&f.path, "demo-one");
    row["autostart"] = json!({"branch":"old","paused":false,"lastAttemptBootId":"private-attempt",
        "lastResult":{"at":"2026-01-01T00:00:00Z","reason":null,"status":"started"}});
    let initial = json!({"version":1,"projects":[row],"autostartGlobal":{"paused":false,
       "loginRun":{"runId":"private-run","bootId":"private-boot","inProgress":true,
       "startedAt":"2026-01-02T00:00:00Z","pending":["id-demo-one"],"started":[],"failed":[]}}});
    fs::write(&path, initial.to_string()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let read = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    let result = policy(&f, &["add", "Demo_One", "--branch", "Fix/test"]);
    assert_eq!(
        result["data"]["projects"][0]["autostart"]["branch"],
        "fix-test"
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        read()["autostartGlobal"]["loginRun"]["waitingForEngine"],
        false
    );
    assert_eq!(
        policy(&f, &["pause", "--project", "demo-one"])["data"]["projects"][0]["autostart"]["paused"],
        true
    );
    assert_eq!(
        policy(&f, &["pause"])["data"]["autostart_global"]["paused"],
        true
    );
    let resumed = policy(&f, &["resume", "demo-one"]);
    assert_eq!(
        resumed["data"]["projects"][0]["autostart"]["state"],
        "paused"
    );
    assert_eq!(
        policy(&f, &["resume"])["data"]["projects"][0]["autostart"]["state"],
        "starting"
    );
    let updated = read();
    let new = &updated["projects"][0]["autostart"];
    assert_eq!(new["lastAttemptBootId"], "private-attempt");
    assert_eq!(
        new["lastResult"],
        initial["projects"][0]["autostart"]["lastResult"]
    );
    assert_eq!(
        updated["autostartGlobal"]["loginRun"]["runId"],
        "private-run"
    );
    assert_eq!(
        policy(&f, &["remove"])["data"]["projects"][0]["autostart"]["state"],
        "off"
    );
    assert!(read()["projects"][0].get("autostart").is_none());
}

#[test]
fn invalid_policy_and_untrusted_registrations_stay_untouched() {
    use std::os::unix::fs::symlink;
    let f = fixture();
    let path = f.path.join(".hack/projects.json");
    let mut row = record(&f.path, "app");
    row["autostart"] = json!({"future":true});
    let data = json!({"version":1,"projects":[row]}).to_string();
    fs::write(&path, &data).unwrap();
    assert_eq!(policy(&f, &["add"])["error"]["code"], "E_CONFIG_INVALID");
    assert_eq!(
        policy(&f, &["pause", "app"])["data"]["projects"][0]["autostart"]["state"],
        "needs_attention"
    );
    for args in [
        &["add", "app", "--project", "app"][..],
        &["add", "--branch", "not.valid"],
        &["resume", "nosuch"],
    ] {
        assert_eq!(policy(&f, args)["error"]["code"], "E_USAGE");
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), data);
    let other = f.path.join("external");
    fs::rename(&path, &other).unwrap();
    symlink(&other, &path).unwrap();
    assert!(
        !f.cmd()
            .args(["autostart", "remove"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(path.is_symlink());
    assert_eq!(fs::read_to_string(other).unwrap(), data);
}

#[test]
fn a_paused_login_pass_finishes_only_the_prior_run() {
    let f = fixture();
    let path = f.path.join(".hack/projects.json");
    assert_eq!(
        policy(&f, &["run", "--engine-wait-ms", "0"])["error"]["code"],
        "E_USAGE"
    );
    assert!(!path.exists());
    assert_eq!(policy(&f, &["run"])["data"]["waiting_for_engine"], false);
    assert!(!path.exists());
    let mut row = record(&f.path, "demo-one");
    row["autostart"] = json!({"branch":null,"paused":false,"lastAttemptBootId":"private-attempt","lastResult":null});
    let data = json!({"version":1,"projects":[row],"autostartGlobal":{"paused":true,
       "loginRun":{"runId":"private-run","bootId":"private-boot","inProgress":true,
       "startedAt":"2026-01-02T00:00:00Z","pending":["id-demo-one"],"started":[],"failed":["id-second"]}}});
    fs::write(&path, data.to_string()).unwrap();
    let view = policy(&f, &["run", "--engine-wait-ms", "1"]);
    let report = &view["data"]["autostart_global"]["login_run"];
    assert_eq!(report["in_progress"], false);
    assert_eq!(report["pending"], json!([]));
    assert_eq!(report["failed"], json!(["id-second"]));
    let current: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(current["projects"], data["projects"]);
    assert_eq!(
        current["autostartGlobal"]["loginRun"]["runId"],
        "private-run"
    );
}

// Keep the Docker CLI restricted to the recording script even when the
// project directory is gone. These tests never call a real rm.
fn prune_in(f: &Fixture, extra: &[&str]) -> Value {
    let out = f
        .cmd()
        .env("DOCKER_HOST", "unix:///fixture/no-socket")
        .env("HACK_HOME", f.path.join("state"))
        .args(["projects", "prune", "--json"])
        .args(extra)
        .output()
        .unwrap();
    let value: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
    assert_eq!(value["ok"], out.status.success());
    value
}
fn prune_fixture() -> Fixture {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let f = Fixture::new();
    let state = f.path.join("state");
    fs::DirBuilder::new().mode(0o700).create(&state).unwrap();
    let mut kept = record(&f.path, "active");
    kept["worktrees"] = json!([{"path":f.path.join("copy"),"lastSeenAt":"today"}]);
    let path = state.join("projects.json");
    fs::write(
        &path,
        json!({"version":1,"projects":[kept,record(&f.path.join("gone"),"gone")]}).to_string(),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    f.script("docker", "echo offline >&2;exit 1");
    f.script("hack-cli-compat", "touch transfer;exit 71");
    f
}

#[test]
fn preview_does_not_mutate_and_offline_pruning_checks_missing_paths_under_lock() {
    let f = prune_fixture();
    let state = f.path.join("state/projects.json");
    let before = fs::read(&state).unwrap();
    let preview = prune_in(&f, &["--dry-run"]);
    assert_eq!(preview["data"]["runtimeOk"], false);
    assert_eq!(preview["data"]["registryCandidates"][0]["name"], "gone");
    assert_eq!(preview["data"]["worktreeCandidates"][0]["name"], "active");
    assert_eq!(fs::read(&state).unwrap(), before);
    assert!(!f.path.join("state/projects.json.lock").exists());
    f.script(
        "docker",
        r#"
if [ "$1" = ps ]; then mkdir "$HOME/gone"; fi
echo offline >&2; exit 1
"#,
    );
    let applied = prune_in(&f, &[]);
    assert_eq!(applied["data"]["runtimeError"], "offline");
    assert_eq!(applied["data"]["removedRegistryEntries"], json!([]));
    assert_eq!(
        applied["data"]["removedWorktreeRecords"][0]["name"],
        "active"
    );
    let saved: Value = serde_json::from_slice(&fs::read(state).unwrap()).unwrap();
    assert_eq!(saved["projects"].as_array().unwrap().len(), 2);
    assert_eq!(saved["projects"][0]["worktrees"], json!([]));
    assert!(!f.path.join("transfer").exists());
}

#[test]
fn do_not_prune_a_replaced_group_or_declare_a_failed_removal_successful() {
    for scenario in ["changed", "daemon", "restore", "denied", "ok"] {
        let f = prune_fixture();
        fs::write(f.path.join("scenario"), scenario).unwrap();
        let first = "1".repeat(64);
        let other = "2".repeat(64);
        for (id, file) in [(&first, "old"), (&other, "new")] {
            let labels = json!({"com.docker.compose.project":"gone","com.docker.compose.project.working_dir":f.path.join("gone/.hack"),"com.docker.compose.service":"api"});
            fs::write(
                f.path.join(file),
                json!({"ID":id,"Names":"api","State":"running"}).to_string(),
            )
            .unwrap();
            fs::write(
                f.path.join(id),
                json!({"Id":id,"Config":{"Labels":labels}}).to_string(),
            )
            .unwrap();
        }
        f.script("docker",r#"
case "$1" in
 info) if [ -f listed ] && grep -q daemon scenario;then echo other-engine;else echo test-engine;fi;;
 ps) if [ -f listed ] && grep -q changed scenario;then cat new;else cat old;fi
     if [ -f listed ] && grep -q restore scenario;then mkdir -p gone/.hack;touch gone/.hack/docker-compose.yml;fi
     touch listed;;
 inspect) cat "$4";;
 rm) echo "$*" >> removals; if grep -q denied scenario; then exit 2;fi;;
 *) exit 91;;
esac
"#);
        let preview = prune_in(&f, &["--project", "gone", "--dry-run"]);
        assert_eq!(preview["data"]["candidateContainerCount"], 1, "{preview}");
        fs::remove_file(f.path.join("listed")).unwrap();
        let result = prune_in(&f, &["--project", "gone"]);
        assert_eq!(result["ok"], scenario == "ok", "{scenario}: {result}");
        if matches!(scenario, "denied" | "ok") {
            assert_eq!(
                fs::read_to_string(f.path.join("removals")).unwrap(),
                format!("rm -f {first}\n")
            );
        } else {
            assert!(!f.path.join("removals").exists());
            let file = fs::read_to_string(f.path.join("state/projects.json")).unwrap();
            assert!(file.contains("id-gone"));
        }
        assert!(!f.path.join("transfer").exists());
    }
}

#[test]
fn live_projection_uses_fresh_inspection_and_never_edits_registration() {
    let f = fixture();
    let checkout = f.path.join("checkout");
    let dir = checkout.join(".hack");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("hack.config.json"),
        r#"{"name":"demo","dev_host":"demo.hack"}"#,
    )
    .unwrap();
    fs::write(dir.join("docker-compose.yml"),"name: demo\nservices:\n  web:\n    image: scratch\n    depends_on:\n      job: {condition: service_completed_successfully}\n  job:\n    image: scratch\n  debug:\n    image: scratch\n    profiles: [tools]\n").unwrap();
    let registry = f.path.join(".hack/projects.json");
    let before =
        serde_json::to_vec(&json!({"version":1,"projects":[record(&checkout,"demo")]})).unwrap();
    fs::write(&registry, &before).unwrap();
    let snapshot = registry.metadata().unwrap().modified().unwrap();
    let mut base = String::new();
    let mut inspect = vec![];
    for (i, (service, project, state)) in [
        ("web", "demo", "running"),
        ("job", "demo", "exited"),
        ("web", "demo--dev", "running"),
        ("web", "demo--other", "running"),
    ]
    .iter()
    .enumerate()
    {
        let id = format!("{i:064x}");
        base.push_str(&format!(
            "{}\n",
            json!({"ID":id,"State":state,"Status":"misleading prose","Names":service})
        ));
        let path = if i == 3 {
            f.path.as_path()
        } else {
            dir.as_path()
        };
        inspect.push(json!({"Id":id,"Config":{"Env":["UNLISTED=private-fixture"],"Image":"scratch","Labels":{"com.docker.compose.project":project,"com.docker.compose.service":service,"com.docker.compose.project.working_dir":path}},"State":{"Status":state,"ExitCode":0,"StartedAt":"2025-12-02T11:00:00.123456Z"}}));
    }
    fs::write(f.path.join("listing"), base).unwrap();
    f.script(
        "docker",
        r#"
test -z "${HACK_ENV_SECRET_KEY+x}" || exit 80
case "$1" in
    info) echo "Docker Desktop";;
    ps) /bin/cat "$HOME/listing";;
    inspect) /bin/cat "$HOME/current";;
    *) exit 84;;
esac
"#,
    );
    let fetch = |flags: &[&str], detail: &[Value]| {
        fs::write(f.path.join("current"), serde_json::to_vec(detail).unwrap()).unwrap();
        let out = invoke(&f)
            .env("HACK_ENV_SECRET_KEY", "synthetic")
            .env("HACK_RUNTIME_BACKEND", "compose")
            .args(["--runtime", "--timings"])
            .args(flags)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(!String::from_utf8_lossy(&out.stdout).contains("private-fixture"));
        let timings: Value = serde_json::from_slice(&out.stderr).unwrap();
        assert_eq!(timings["response_bytes"], out.stdout.len());
        assert!(timings["phases_ms"]["docker_list_ms"].is_number());
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["data"]["runtime_requested"], true);
        assert_eq!(doc["data"]["runtime_ok"], true);
        doc["data"]["projects"].clone()
    };
    let rows = fetch(&["--all"], &inspect);
    assert_eq!(rows[0]["state"], "running");
    assert_eq!(rows[0]["provider"], "Docker Desktop");
    assert_eq!(rows[0]["services"][1]["completed"], true);
    assert_eq!(rows[0]["branch_runtime"][1]["checkout_verified"], false);
    assert_eq!(rows[1]["name"], "demo--other");
    assert_eq!(rows[1]["kind"], "unregistered");
    assert_eq!(
        fetch(&["--branch", "dev", "--project", "demo"], &inspect)[0]["open_url"],
        "https://dev.demo.hack"
    );
    let summary = fetch(&["--summary"], &inspect);
    assert_eq!(summary[0]["container_count"], 4);
    assert_eq!(summary[0]["running_container_count"], 3);
    inspect[0]["State"]["Health"] = json!({"Status":"unhealthy"});
    assert_eq!(fetch(&[], &inspect)[0]["state"], "degraded");
    inspect[0]["State"]["Status"] = json!("exited");
    let observed = fetch(&[], &inspect);
    assert_eq!(observed[0]["state"], "unknown");
    assert!(observed[0]["services"][2]["ready"].is_null());
    assert_eq!(observed[0]["status"], "running");
    assert_eq!(fs::read(&registry).unwrap(), before);
    assert_eq!(registry.metadata().unwrap().modified().unwrap(), snapshot);
}

#[test]
fn a_branch_owned_by_another_checkout_never_follows_a_filtered_name() {
    let f = fixture();
    let left = f.path.join("one");
    let right = f.path.join("two");
    for (path, name) in [(&left, "one"), (&right, "two")] {
        let dir = path.join(".hack");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("docker-compose.yml"),
            format!("name: {name}\nservices:\n  web:\n    image: scratch\n"),
        )
        .unwrap();
        fs::write(
            dir.join("hack.config.json"),
            json!({"name":name}).to_string(),
        )
        .unwrap();
    }
    fs::write(
        f.path.join(".hack/projects.json"),
        json!({"version":1,"projects":[record(&left,"one"),record(&right,"two")]}).to_string(),
    )
    .unwrap();
    f.script("docker",r#"
if test "$1" = ps; then
  printf '{"ID":"test","State":"running","Labels":"com.docker.compose.project=one--dev,com.docker.compose.service=web,com.docker.compose.project.working_dir=%s/two/.hack"}\n' "$HOME"
fi
"#);
    let out = invoke(&f)
        .env("HACK_RUNTIME_BACKEND", "compose")
        .args(["--runtime", "--project", "one"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    let rows = &json["data"]["projects"];
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["branch_runtime"], json!([]));
    assert_eq!(rows[0]["state"], "stopped");
}

fn direct_listing(f: &Fixture, cwd: &Path) -> Command {
    let mut cmd = f.cmd();
    cmd.env("PATH", &f.path)
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
        .current_dir(cwd)
        .args(["projects", "--json"]);
    cmd
}

fn listing_checkout(f: &Fixture) -> std::path::PathBuf {
    let checkout = f.path.join("checkout");
    let dir = checkout.join(".hack");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("hack.config.json"),
        r#"{"name":"demo","dev_host":"demo.hack"}"#,
    )
    .unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        "name: demo\nservices:\n  web:\n    image: scratch\n",
    )
    .unwrap();
    f.script(
        "docker",
        r#"case "$1" in info) echo 'Docker Engine';;ps) exit 0;;esac"#,
    );
    checkout
}

#[test]
fn direct_registry_discovery_is_independent_of_the_visible_filter() {
    let f = fixture();
    let checkout = listing_checkout(&f);
    let path = f.path.join(".hack/projects.json");
    let out = direct_listing(&f, &checkout)
        .args(["--no-daemon", "--project", "other"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let body: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(body["projects"], json!([]));
    assert!(body.get("observe").is_none() && body.get("data").is_none());
    let bytes = fs::read(&path).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(saved["projects"][0]["repoRoot"], checkout.to_str().unwrap());
    assert_eq!(saved["projects"][0]["devHost"], "demo.hack");
    let out = direct_listing(&f, &checkout)
        .arg("--summary")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let listing: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        listing["projects"][0]["project_id"],
        saved["projects"][0]["id"]
    );
    assert_eq!(listing["projects"][0]["status"], "stopped");
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn direct_listing_never_rebinds_a_name_or_edits_after_a_racing_writer() {
    let f = fixture();
    let checkout = listing_checkout(&f);
    let path = f.path.join(".hack/projects.json");
    let other = f.path.join("unrelated");
    fs::create_dir_all(&other).unwrap();
    let bytes =
        serde_json::to_vec(&json!({"version":1,"projects":[record(&other,"demo")]})).unwrap();
    fs::write(&path, &bytes).unwrap();
    let out = direct_listing(&f, &checkout).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let listing: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(listing["projects"][0]["project_id"], "id-demo");
    assert_eq!(listing["projects"][0]["repo_root"], other.to_str().unwrap());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::write(&path, r#"{"version":1,"projects":[]}"#).unwrap();
    f.script(
        "tmux",
        r#"echo '{"version":1,"projects":[],"concurrent":true}' > "$HOME/.hack/projects.json""#,
    );
    let out = direct_listing(&f, &checkout).output().unwrap();
    assert!(!out.status.success());
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["concurrent"], true);
    assert_eq!(saved["projects"], json!([]));
    assert!(!f.path.join(".hack/projects.json.lock").exists());
}

#[test]
fn listing_rechecks_both_the_checkout_and_the_original_registry_file() {
    for race in [
        r#"/bin/cp "$HOME/.hack/projects.json" "$HOME/next" && /bin/mv "$HOME/next" "$HOME/.hack/projects.json""#,
        r#"echo '{"name":"changed"}' > "$HOME/checkout/.hack/hack.config.json""#,
    ] {
        let f = fixture();
        let checkout = listing_checkout(&f);
        let path = f.path.join(".hack/projects.json");
        let before = r#"{"version":1,"projects":[]}"#;
        fs::write(&path, before).unwrap();
        f.script("tmux", race);
        let out = direct_listing(&f, &checkout).output().unwrap();
        assert!(!out.status.success(), "{out:?}");
        assert_eq!(fs::read_to_string(path).unwrap(), before);
        assert!(!f.path.join(".hack/projects.json.lock").exists());
    }
}

#[test]
fn automatic_pruning_respects_the_temporary_home_and_rechecks_recreated_directories() {
    let f = fixture();
    let checkout = listing_checkout(&f);
    let home = f.path.join("sandbox");
    fs::create_dir_all(home.join(".hack")).unwrap();
    let state = home.join(".hack/projects.json");
    let protected = home.join("missing");
    // A dynamic temporary directory containing HOME is deliberately
    // ineligible. An outer system /tmp must not hide that distinction.
    let temporary = f.path.join("prunable");
    fs::create_dir(&temporary).unwrap();
    let expired = temporary.join("expired");
    let old =
        json!({"version":1,"projects":[record(&protected,"protected"),record(&expired,"expired")]})
            .to_string();
    fs::write(&state, &old).unwrap();
    let out = invoke(&f)
        .env("HOME", &home)
        .env("TMPDIR", &temporary)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read_to_string(&state).unwrap(), old);
    f.script("tmux", &format!("/bin/mkdir '{}'", expired.display()));
    let out = direct_listing(&f, &checkout)
        .env("HOME", &home)
        .env("TMPDIR", &temporary)
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(fs::read_to_string(&state).unwrap(), old);
    fs::remove_dir(&expired).unwrap();
    f.script("tmux", "exit 0");
    let out = direct_listing(&f, &checkout)
        .env("HOME", &home)
        .env("TMPDIR", &temporary)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let data: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    let names: Vec<_> = data["projects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["protected", "demo"]);
}

#[test]
fn metadata_describes_commands_and_branch_usage_without_running_or_rewriting_them() {
    use std::os::unix::fs::PermissionsExt;

    let f = fixture();
    let checkout = listing_checkout(&f);
    let dir = checkout.join(".hack");
    fs::create_dir_all(dir.join(".internal")).unwrap();
    let path = dir.join(".internal/branch-usage.json");
    let usage = r#"{"version":1,"branches":{"blue":{"last_used_at":"2026-02-01T01:00:00.123Z","name":"local blue"}}}"#;
    fs::write(&path, usage).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(
        dir.join("hack.branches.json"),
        r#"{"version":1,"branches":[{"slug":"blue","name":"Blue"}]}"#,
    )
    .unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  web:\n    build: .\n",
    )
    .unwrap();
    fs::write(dir.join(".env"), "SAMPLE=private-example-value\n").unwrap();
    fs::write(dir.join("hack.config.json"),r#"{"name":"demo","dev_host":"demo.hack","startup":["echo started > ran", {"name":"server","persistent":true,"run":"echo server > ran"}]}"#).unwrap();

    let out = direct_listing(&f, &checkout)
        .arg("--meta")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!String::from_utf8_lossy(&out.stdout).contains("private-example-value"));
    let payload: Value = serde_json::from_slice(&out.stdout).unwrap();
    let row = &payload["projects"][0];
    assert_eq!(
        row["lifecycle"]["up_before"][0]["command"],
        "echo started > ran"
    );
    assert_eq!(row["lifecycle"]["processes"][0]["name"], "server");
    assert_eq!(row["compose_project"], "hack");
    assert_eq!(row["branch_copies"][0]["compose_project"], "demo--blue");
    assert_eq!(row["branch_copies"][0]["branch_name"], "Blue");
    assert_eq!(
        row["meta"]["hackBranches"]["branches"][0]["last_used_at"],
        "2026-02-01T01:00:00.123Z"
    );
    assert_eq!(row["meta"]["composeBuild"]["services"][0]["build"], true);
    assert_eq!(fs::read_to_string(&path).unwrap(), usage);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert!(!checkout.join("ran").exists() && !dir.join("ran").exists());
}

#[test]
fn unsafe_service_search_path_refuses_without_claiming_or_replaying_a_project() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    let path = f.path.join(".hack/projects.json");
    let bin = f.path.join(".hack/bin");
    fs::create_dir_all(&bin).unwrap();
    let program = bin.join("future");
    fs::write(&program, "").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o622)).unwrap();
    let make = |name: &str, paused: bool| {
        let mut row = record(&f.path, name);
        row["autostart"] = json!({"branch":"qa","paused":paused,"lastAttemptBootId":"private-attempt","lastResult":null});
        row
    };
    let input =
        json!({"version":1,"projects":[make("web",false),make("db",false),make("hold",true)]});
    fs::write(&path, input.to_string()).unwrap();
    let result = policy(&f, &["run", "--engine-wait-ms", "1"]);
    assert_eq!(result["data"]["waiting_for_engine"], false);
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let run = &saved["autostartGlobal"]["loginRun"];
    assert_eq!(run["inProgress"], false);
    assert_eq!(run["pending"], json!([]));
    assert_eq!(run["failed"], json!(["id-db", "id-web"]));
    for row in &saved["projects"].as_array().unwrap()[..2] {
        let mark = &row["autostart"];
        assert_eq!(mark["lastAttemptBootId"], "private-attempt");
        assert_eq!(mark["lastResult"]["status"], "skipped");
        assert_eq!(mark["lastResult"]["reason"], "executable_path_untrusted");
    }
    assert_eq!(input["projects"][2], saved["projects"][2]);
}

#[test]
fn offline_base_listing_never_reads_a_native_run_or_hides_a_branch() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::DirBuilderExt;
    let f = fixture();
    f.script("hack-cli-compat", "exit 23");
    let project = f.path.join("lab");
    let dir = project.join(".hack");
    let runs = dir.join(".internal/native-runs");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&runs)
        .unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        "name: lab\nservices:\n  app: {image: local}\n",
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/projects.json"),
        serde_json::to_vec(&json!({"version":1,"projects":[record(&project,"lab")]})).unwrap(),
    )
    .unwrap();
    let base = runs.join(format!(
        "{:x}.json",
        hack_runtime_core::Hex(Sha256::digest(b"null"))
    ));
    fs::write(&base, b"unreadable-as-a-mapping").unwrap();
    let show = || {
        let mut cmd = invoke(&f);
        cmd.env("HACK_RUNTIME_BACKEND", "native")
            .args(["--project", "lab"]);
        cmd
    };
    let result = read(&mut show());
    let row = &result["projects"][0];
    assert_eq!(row["backend"], "native");
    assert_eq!(row["state_reason"], "native-observer-required");
    assert_eq!(row["services"][0]["state"], "unknown");
    assert!(!result.to_string().contains("unreadable-as-a-mapping"));
    assert!(!f.path.join("engine-calls").exists());
    fs::write(
        runs.join(format!(
            "{:x}.json",
            hack_runtime_core::Hex(Sha256::digest(br#""other""#))
        )),
        b"{}",
    )
    .unwrap();
    assert_eq!(show().status().unwrap().code(), Some(23));
    assert_eq!(fs::read(base).unwrap(), b"unreadable-as-a-mapping");
    assert!(!f.path.join("engine-calls").exists());
}

fn observe_saved_copy(reference: Option<&Path>) {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let f = fixture();
    f.script("tmux", "exit 1");
    f.script("hack-cli-compat", "exit 23");
    // The reference checks linked worktrees with Git. A Git read is
    // distinct from an engine or daemon probe in the offline contract.
    f.script("git", "echo probe >> git-calls; exit 1");
    let project = f.path.join("lab");
    let dir = project.join(".hack");
    let runs = dir.join(".internal/native-runs");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&runs)
        .unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        "name: lab\nservices:\n  web:\n    image: local\n    labels: {caddy: 'web.lab.test'}\n",
    )
    .unwrap();
    fs::write(
        dir.join("hack.config.json"),
        r#"{"name":"lab","dev_host":"lab.test","localDirectories":[],
            "ownership":{"mode":"local"},"oauth":{"enabled":false,"tld":"gy"},
            "internal":{"dns":false,"tls":false}}"#,
    )
    .unwrap();
    fs::write(
        f.path.join(".hack/projects.json"),
        serde_json::to_vec(&json!({"version":1,"projects":[record(&project,"lab")]})).unwrap(),
    )
    .unwrap();
    let slug = "feature-copy";
    let key = format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(serde_json::to_vec(slug).unwrap()))
    );
    let file = runs.join(format!("{key}.json"));
    fs::write(
        &file,
        serde_json::to_vec(
            &json!({"scope":{"branch":slug},"run":{"phase":"ignored-by-offline-view"}}),
        )
        .unwrap(),
    )
    .unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(runs.join(format!("{key}.down-hooks.json")), b"{}").unwrap();
    let before = file.metadata().unwrap().modified().unwrap();
    for engine in [None, Some("native")] {
        for branch in [None, Some("feature/copy"), Some("missing")] {
            let fetch = |binary: &Path| {
                let mut cmd = f.command_at(binary);
                cmd.env("PATH", &f.path).args([
                    "projects",
                    "--observe",
                    "--project",
                    "lab",
                    "--json",
                    "--no-daemon",
                ]);
                if let Some(engine) = engine {
                    cmd.env("HACK_RUNTIME_BACKEND", engine);
                }
                if let Some(name) = branch {
                    cmd.args(["--branch", name]);
                }
                let mut data = read(&mut cmd);
                let date = data
                    .as_object_mut()
                    .unwrap()
                    .remove("generated_at")
                    .unwrap();
                assert!(
                    time::OffsetDateTime::parse(
                        date.as_str().unwrap(),
                        &time::format_description::well_known::Rfc3339
                    )
                    .is_ok()
                );
                data
            };
            let git_calls = || fs::read(f.path.join("git-calls")).unwrap_or_default();
            let before = git_calls();
            let report = fetch(&f.binary);
            assert_eq!(before, git_calls());
            if let Some(path) = reference {
                assert_eq!(report, fetch(path), "engine {engine:?} branch {branch:?}");
            }
            let row = &report["projects"][0];
            let records = row["native_branch_runtime"].as_array().unwrap();
            if branch == Some("missing") {
                assert!(records.is_empty());
                continue;
            }
            assert_eq!(records.len(), 1);
            let identity = &records[0];
            assert_eq!(identity["branch"], slug);
            assert_eq!(identity["state"], "recorded");
            assert_eq!(identity["url"], "https://feature-copy.lab.test");
            assert_eq!(identity["checkout"]["root"], json!(project));
            assert_eq!(
                identity["hosts"]["web"],
                json!(["web.feature-copy.lab.test"])
            );
            if branch.is_some() {
                assert_eq!(row["state"], "unknown");
                assert_eq!(row["runtime_status"], "unknown");
                assert!(row["runtime"].is_null());
            }
            assert!(!report.to_string().contains("ignored-by-offline-view"));
        }
    }
    assert_eq!(file.metadata().unwrap().modified().unwrap(), before);
    assert!(!f.path.join("engine-calls").exists());
}

#[test]
fn offline_saved_native_copy_is_identity_without_runtime_authority() {
    observe_saved_copy(None);
}

#[test]
#[ignore = "requires a compiled TypeScript CLI with saved branch observations"]
fn offline_native_copy_matches_the_typescript_view() {
    let path = std::env::var_os("HACK_CLI_REFERENCE").unwrap();
    observe_saved_copy(Some(Path::new(&path)));
}

#[cfg(direct_authored)]
fn linked_listing(reference: Option<&Path>) {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 23");
    f.script("tmux", "exit 1");
    f.script("git", "exit 1");
    f.script("docker", "exit 0");
    let home = f.path.join("home");
    fs::create_dir(&home).unwrap();
    fs::rename(f.path.join(".hack"), home.join(".hack")).unwrap();
    let primary = f.path.join("primary");
    let linked = f.path.join("linked");
    let registry = home.join(".hack/projects.json");
    let mut project = record(&primary, "lab");
    for root in [&primary, &linked] {
        fs::create_dir_all(root.join(".hack")).unwrap();
        fs::write(
            root.join(".hack/hack.project.json"),
            r#"{"schema_version":1,"name":"lab","services":{"app":{"image":"busybox:1.37"}}}"#,
        )
        .unwrap();
    }
    fs::create_dir_all(primary.join(".git/worktrees/linked")).unwrap();
    let seen = "2026-02-02T00:00:00Z";
    project["worktrees"] = json!([{"path":linked,"branch":"saved-name","lastSeenAt":seen},{"path":f.path.join("gone"),"lastSeenAt":seen}]);
    let saved = serde_json::to_vec(&json!({"version":1,"projects":[project]})).unwrap();
    fs::write(&registry, &saved).unwrap();
    let fetch = |exe: &Path, cwd: &Path, args: &[&str]| {
        let out = f
            .command_at(exe)
            .current_dir(cwd)
            .env("HOME", &home)
            .env("PATH", &f.path)
            .env("HACK_RUNTIME_BACKEND", "native")
            .args(["projects", "--json", "--no-daemon"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "listing {args:?} failed with {}",
            out.status
        );
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        let data = if args.contains(&"--observe") {
            assert_eq!(result["ok"], true);
            &result["data"]
        } else {
            &result
        };
        let rows = data["projects"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(fs::read(&registry).unwrap(), saved);
        rows[0].clone()
    };
    for cwd in [&f.path, &primary, &linked] {
        for args in [&[][..], &["--project", "lab"], &["--observe", "--runtime"]] {
            let expected = reference.map(|exe| fetch(exe, cwd, args));
            let item = fetch(&f.binary, cwd, args);
            assert_eq!(item["worktrees"][0]["branch"], "saved-name");
            assert_eq!(item["worktrees"][1]["branch"], Value::Null);
            assert_eq!(item["worktrees"][1]["last_seen_at"], seen);
            if let Some(expected) = expected {
                assert_eq!(item, expected);
            }
        }
    }
}

#[cfg(direct_authored)]
#[test]
fn linked_listing_retains_the_registered_identity() {
    linked_listing(None);
}

#[cfg(direct_authored)]
#[test]
#[ignore = "requires the compiled TypeScript CLI"]
fn linked_listing_matches_typescript() {
    linked_listing(Some(Path::new(
        &std::env::var_os("HACK_CLI_REFERENCE").unwrap(),
    )));
}

fn observe_linked_authored(reference: Option<&Path>) {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
    let f = fixture();
    f.script("tmux", "exit 1");
    f.script("git", "echo probe >> git-calls; exit 1");
    f.script("hack-cli-compat", "exit 23");
    let primary = f.path.join("primary");
    let linked = f.path.join("linked");
    let gone = f.path.join("gone");
    let registry = f.path.join(".hack/projects.json");
    let mut project = record(&primary, "lab");
    for (root, branch) in [(&primary, "primary-QA"), (&linked, "linked-QA")] {
        let dir = root.join(".hack");
        let runs = dir.join(".internal/native-authored-runs");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&runs)
            .unwrap();
        fs::write(
            dir.join("hack.project.json"),
            r#"{"schema_version":1,"name":"lab","services":{"app":{"image":"busybox:1.37"}}}"#,
        )
        .unwrap();
        let key = format!(
            "{:x}",
            hack_runtime_core::Hex(Sha256::digest(serde_json::to_vec(branch).unwrap()))
        );
        let file = runs.join(format!("{key}.json"));
        fs::write(
            &file,
            serde_json::to_vec(&json!({"scope":{"branch":branch},"run":{"phase":"offline-only"}}))
                .unwrap(),
        )
        .unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::create_dir_all(primary.join(".git/worktrees/linked")).unwrap();
    let show = |exe: &Path| {
        let mut cmd = f.command_at(exe);
        cmd.env("PATH", &f.path)
            .env("HACK_RUNTIME_BACKEND", "native")
            .args(["projects", "--observe", "--json", "--no-daemon"]);
        cmd
    };
    let fetch = |exe: &Path, args: &[&str]| {
        let mut result = read(show(exe).args(args));
        result
            .as_object_mut()
            .unwrap()
            .remove("generated_at")
            .unwrap();
        result
    };
    let save = |project: &Value| {
        fs::write(
            &registry,
            serde_json::to_vec(&json!({"version":1,"projects":[project]})).unwrap(),
        )
        .unwrap()
    };
    let seen = "2026-02-02T00:00:00Z";
    for trees in [
        None,
        Some(json!([])),
        Some(json!([{"path":&gone,"lastSeenAt":seen}])),
        Some(json!([
            {"path":&linked,"lastSeenAt":seen,"branch":"registered"},
            {"path":&gone,"lastSeenAt":seen}
        ])),
    ] {
        if let Some(trees) = trees {
            project["worktrees"] = trees;
        }
        save(&project);
        let original = fs::read(&registry).unwrap();
        let calls = || fs::read(f.path.join("git-calls")).unwrap_or_default();
        let before = calls();
        let result = fetch(&f.binary, &[]);
        assert_eq!(before, calls());
        assert_eq!(original, fs::read(&registry).unwrap());
        if let Some(reference) = reference {
            assert_eq!(result, fetch(reference, &[]));
        }
        let item = &result["projects"][0];
        let views = item["native_branch_runtime"].as_array().unwrap();
        assert_eq!(views[0]["checkout"]["kind"], "primary");
        assert_eq!(views[0]["branch"], "primary-QA");
        let count = project["worktrees"].as_array().map_or(0, Vec::len);
        assert_eq!(item["worktrees"].is_null(), count == 0);
        assert_eq!(views.len(), 1 + usize::from(count == 2));
        if count == 2 {
            assert_eq!(item["worktrees"][0]["branch"], "registered");
            assert_eq!(item["worktrees"][1]["branch"], Value::Null);
            assert_eq!(item["worktrees"][1]["last_seen_at"], seen);
            assert_eq!(views[1]["branch"], "linked-QA");
            assert_eq!(views[1]["state"], "recorded");
            assert_eq!(
                views[1]["checkout"],
                json!({"root":&linked,"project_dir":linked.join(".hack"),"kind":"worktree"})
            );
            assert!(views[1]["url"].is_null());
        }
        assert!(!item.to_string().contains("offline-only"));
    }
    for (branch, n) in [("linked-QA", 1), (" linked-QA ", 1), ("linked-qa", 0)] {
        let args = ["--branch", branch];
        let result = fetch(&f.binary, &args);
        if let Some(reference) = reference {
            assert_eq!(result, fetch(reference, &args));
        }
        assert_eq!(result["branch"], "linked-qa");
        assert_eq!(result["projects"].as_array().unwrap().len(), n);
        if n > 0 {
            let records = &result["projects"][0]["native_branch_runtime"];
            assert_eq!(records.as_array().unwrap().len(), 1);
            assert_eq!(records[0]["branch"], "linked-QA");
        }
    }
    // A registered path cannot redirect a private branch lookup.
    symlink(&linked, &gone).unwrap();
    let output = show(&f.binary).output().unwrap();
    assert_eq!(output.status.code(), Some(23));
    assert!(output.stdout.is_empty());
    assert!(!f.path.join("engine-calls").exists());
}

#[test]
fn offline_authored_list_uses_registered_checkouts_only() {
    observe_linked_authored(None);
}

#[test]
#[ignore = "requires a compiled TypeScript CLI with linked checkout observations"]
fn offline_linked_authored_list_matches_typescript() {
    let path = std::env::var_os("HACK_CLI_REFERENCE").unwrap();
    observe_linked_authored(Some(Path::new(&path)));
}
