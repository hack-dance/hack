mod common;
use common::Fixture;
use hack_runtime_core::Hex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

const TOKEN: &str = "example-owner-only";
const HELPER: &str = "hack-lifecycle-supervisor";

fn private(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
fn fixture() -> (Fixture, PathBuf, Value) {
    let f = Fixture::new();
    let home = f.path.join(".hack");
    let repo = f.path.join("base");
    let other = f.path.join("linked");
    let dir = other.join(".hack");
    let lifecycle = dir.join(".internal/lifecycle");
    private(&repo.join(".hack"));
    private(&lifecycle);
    let id = format!(
        "{:x}",
        Hex(Sha256::digest(
            serde_json::to_vec(&json!([dir, "demo"])).unwrap()
        ))
    );
    let root = home.join("lifecycle-supervisors").join(id);
    private(&root);
    let created = "2026-01-02T00:00:00.000Z";
    let registry = json!({"version":1,"projects":[{
        "id":"sample","name":"demo","repoRoot":repo,"projectDir":repo.join(".hack"),
        "projectDirName":".hack","createdAt":created,"worktrees":[{"path":other,"branch":"feature","lastSeenAt":created}]}]});
    fs::write(home.join("projects.json"), registry.to_string()).unwrap();
    let row = json!({"projectName":"demo","sessionName":"demo.session","backend":"supervisor",
        "composeProject":"demo","updatedAt":created,"ownershipToken":TOKEN,"supervisorRoot":root,
        "processes":[{"name":"server","windowName":"web","logPath":lifecycle.join("demo.log")}]});
    let journal = lifecycle.join("state.json");
    fs::write(&journal, json!({"entries":[row]}).to_string()).unwrap();
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
    f.script("hack-cli-compat", "echo replay >> replay; exit 79");
    stub(&f, "");
    let receipt = json!({"version":1,"supervisorPid":0,"outcome":"observed","processes":[{
        "version":1,"name":"service-example","displayName":"server","ownerToken":TOKEN,
        "guardPid":7301,"processGroupId":7301,"guardStartTime":7,"bootId":"example",
        "uid":unsafe{libc::getuid()},"commandPid":7302,"phase":"running"}],
        "liveProcessNames":["server"],"unknownProcessNames":[]});
    (f, journal, receipt)
}
fn stub(f: &Fixture, during: &str) {
    let script = r#"
dir=${0%/*}
test "$#" = 1
test -z "${HOME+x}${HACK_LIFECYCLE_SUPERVISOR_BINARY+x}${PROJECT_VALUE+x}"
case "$1" in
  --version) echo 'PROTOCOL';;
  status) /bin/cat > "$dir/request"
    DURING
    /bin/cat "$dir/reply";;
  *) exit 81;;
esac"#;
    f.script(
        HELPER,
        &script
            .replace("PROTOCOL", hack_lifecycle_supervisor::VERSION)
            .replace("DURING", during),
    );
}
fn answer(f: &Fixture, receipt: &Value, extra: &[u8]) {
    let body = serde_json::to_vec(receipt).unwrap();
    let mut bytes = (body.len() as u32).to_be_bytes().to_vec();
    bytes.extend(body);
    bytes.extend(extra);
    fs::write(f.path.join("reply"), bytes).unwrap();
}
fn query(f: &Fixture) -> Value {
    let out = f
        .cmd()
        .env("PROJECT_VALUE", "synthetic")
        .env("HACK_LIFECYCLE_SUPERVISOR_BINARY", "/dev/null")
        .args(["host", "ps", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?}", out.status);
    assert!(out.stderr.is_empty());
    assert!(!String::from_utf8_lossy(&out.stdout).contains(TOKEN));
    assert!(!f.path.join("replay").exists());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["lifecycle"].as_array().unwrap().len(), 1);
    doc["lifecycle"][0].clone()
}

#[test]
fn linked_checkout_uses_one_checked_receipt_for_host_status() {
    let (f, journal, mut response) = fixture();
    let before = fs::read(&journal).unwrap();
    answer(&f, &response, &[]);
    let out = f
        .cmd()
        .args(["host", "ps", "--project", "other", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(!f.path.join("request").exists());
    let row = query(&f);
    assert_eq!(row["ownership"], "owned-healthy");
    assert_eq!(row["sessionIds"], json!([7301]));
    assert_eq!(row["projectRoot"], json!(f.path.join("linked")));
    assert!(row["attention"].is_null());
    let input = fs::read(f.path.join("request")).unwrap();
    assert_eq!(
        u32::from_be_bytes(input[..4].try_into().unwrap()) as usize,
        input.len() - 4
    );
    let request: Value = serde_json::from_slice(&input[4..]).unwrap();
    assert!(request["ownerToken"] == TOKEN);
    assert_eq!(request.as_object().unwrap().len(), 3);
    let out = f.cmd().args(["host", "ps"]).output().unwrap();
    assert!(
        out.status.success()
            && String::from_utf8(out.stdout)
                .unwrap()
                .contains("owned-healthy")
    );
    response["liveProcessNames"] = json!([]);
    answer(&f, &response, &[]);
    assert_eq!(query(&f)["attention"], "session_absent_review_state");
    response["unknownProcessNames"] = json!(["server"]);
    answer(&f, &response, &[]);
    assert_eq!(query(&f)["attention"], "ownership_unverified");
    assert!(fs::read(journal).unwrap() == before);
}

#[test]
fn ambiguous_or_replaced_replies_never_certify_a_pid() {
    let (f, _, reply) = fixture();
    for change in [
        "foreign",
        "wrong-pid",
        "duplicate",
        "unlisted",
        "trailing",
        "overlap",
        "version",
    ] {
        let mut response = reply.clone();
        let process = response["processes"][0].clone();
        match change {
            "foreign" => response["processes"][0]["ownerToken"] = "other".into(),
            "wrong-pid" => response["processes"][0]["guardPid"] = 2.into(),
            "duplicate" => response["processes"] = json!([process, process]),
            "unlisted" => response["liveProcessNames"] = json!(["unknown"]),
            "overlap" => response["unknownProcessNames"] = json!(["server"]),
            "version" => response["version"] = 2.into(),
            _ => (),
        }
        answer(&f, &response, if change == "trailing" { b"x" } else { b"" });
        let row = query(&f);
        assert_eq!(row["ownership"], "unknown", "{change}");
        assert!(row.get("sessionIds").is_none());
    }
    answer(&f, &reply, &[]);
    stub(
        &f,
        r#"printf '\n' >> "$dir/linked/.hack/.internal/lifecycle/state.json""#,
    );
    assert_eq!(query(&f)["ownership"], "unknown");
    f.script(HELPER, "echo mismatch");
    assert_eq!(query(&f)["ownership"], "unknown");
}

#[test]
fn checkout_owned_or_missing_state_never_invokes_the_helper() {
    let (f, path, reply) = fixture();
    answer(&f, &reply, &[]);
    let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    doc["entries"][0]["supervisorRoot"] = json!(f.path.join("linked/.hack"));
    fs::write(&path, doc.to_string()).unwrap();
    assert_eq!(query(&f)["ownership"], "unknown");
    fs::write(&path, b"{}").unwrap();
    assert_eq!(query(&f)["attention"], "state_unreadable");
    assert!(!f.path.join("request").exists());
}

#[test]
#[ignore = "requires a matching release archive with a compiled TypeScript CLI"]
fn installed_owner_matches_the_typescript_listing_before_and_after_stop() {
    use hack_lifecycle_supervisor::protocol::{self, Receipt};
    use std::process::{Child, Command, Stdio};

    let (f, journal, _) = fixture();
    let release =
        PathBuf::from(std::env::var_os("HACK_TEST_CLI_ARCHIVE").expect("archive directory"));
    let binary = f.path.join(HELPER);
    fs::copy(release.join(HELPER), &binary).unwrap();
    let doc: Value = serde_json::from_slice(&fs::read(journal).unwrap()).unwrap();
    let root = &doc["entries"][0]["supervisorRoot"];
    let control = json!({"version":1,"root":root,"ownerToken":TOKEN});
    let call = |verb: &str, request: &Value| -> (Child, Receipt) {
        let mut child = Command::new(&binary)
            .current_dir(&f.path)
            .env_clear()
            .arg(verb)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        protocol::write(&mut child.stdin.take().unwrap(), request).unwrap();
        let receipt = protocol::read(&mut child.stdout.take().unwrap()).unwrap();
        (child, receipt)
    };
    let service = json!({"name":"service-example","displayName":"server","argv":["/bin/sleep","20"],
        "cwd":f.path,"env":{}});
    let mut launch = control.clone();
    launch["processes"] = json!([service]);
    let (mut owner, ready) = call("serve", &launch);
    let compare = |expected: &str| {
        let row = query(&f);
        assert_eq!(row["ownership"], expected);
        let out = f
            .command_at(&release.join("hack"))
            .args(["host", "ps", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(!String::from_utf8_lossy(&out.stdout).contains(TOKEN));
        let reference: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(reference["lifecycle"], json!([row]));
    };
    let projects = || {
        for summary in [false, true] {
            let actual = observe(&f, &mut f.cmd(), summary);
            let reference = observe(&f, &mut f.command_at(&release.join("hack")), summary);
            for key in [
                "state",
                "status",
                "services",
                "runtime",
                "host_process_count",
                "container_count",
                "running_container_count",
            ] {
                assert_eq!(actual[key], reference[key], "{key}");
            }
        }
    };
    let observation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_eq!(ready.outcome, "ready");
        compare("owned-healthy");
        runtime(&f);
        projects();
    }));
    let (mut stop, stopped) = call("stop", &control);
    assert!(stop.wait().unwrap().success());
    assert_eq!(stopped.outcome, "stopped");
    assert!(owner.wait().unwrap().success());
    if let Err(e) = observation {
        std::panic::resume_unwind(e)
    }
    compare("absent");
    projects();
}

fn runtime(f: &Fixture) {
    let root = f.path.join("linked");
    let dir = root.join(".hack");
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
    let registry = f.path.join(".hack/projects.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
    doc["projects"][0]["repoRoot"] = json!(root);
    doc["projects"][0]["projectDir"] = json!(dir);
    doc["projects"][0]["worktrees"] = json!([]);
    fs::write(registry, doc.to_string()).unwrap();
    let id = "a".repeat(64);
    let labels = json!({"com.docker.compose.project":"demo","com.docker.compose.service":"web","com.docker.compose.project.working_dir":dir});
    fs::write(
        f.path.join("listing"),
        json!({"ID":id,"State":"running","Status":"Up","Names":"demo-web"}).to_string(),
    )
    .unwrap();
    fs::write(
        f.path.join("details"),
        json!([{"Id":id,"State":{"Status":"running"},"Config":{"Labels":labels}}]).to_string(),
    )
    .unwrap();
    f.script(
        "docker",
        r#"case "$1" in
      info) echo "Docker Desktop";;
      ps) /bin/cat "$HOME/listing";;
      inspect) /bin/cat "$HOME/details";;
      *) exit 84;;
    esac"#,
    );
    f.script("tmux", "exit 1");
}

fn observe(f: &Fixture, cmd: &mut std::process::Command, summary: bool) -> Value {
    cmd.env("PATH", &f.path)
        .args(["projects", "--observe", "--runtime", "--json"]);
    if summary {
        cmd.arg("--summary");
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{:?}", out.status);
    assert!(!f.path.join("replay").exists());
    assert!(!String::from_utf8_lossy(&out.stdout).contains(TOKEN));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["data"]["runtime_ok"], true);
    doc["data"]["projects"][0].clone()
}
#[test]
fn project_status_separates_host_liveness_from_container_counts() {
    let (f, _, mut receipt) = fixture();
    runtime(&f);
    answer(&f, &receipt, &[]);
    let summary = observe(&f, &mut f.cmd(), true);
    assert_eq!(summary["container_count"], 1);
    assert_eq!(summary["running_container_count"], 1);
    assert_eq!(summary["host_process_count"], 1);
    for state in ["running", "exited", "unknown"] {
        receipt["liveProcessNames"] = if state == "running" {
            json!(["server"])
        } else {
            json!([])
        };
        receipt["unknownProcessNames"] = if state == "unknown" {
            json!(["server"])
        } else {
            json!([])
        };
        answer(&f, &receipt, &[]);
        let row = observe(&f, &mut f.cmd(), false);
        let runtime = &row["runtime"]["services"][1]["containers"][0];
        assert_eq!(runtime["state"], state);
        assert_eq!(runtime["labels"]["hack.lifecycle.backend"], "supervisor");
        assert_eq!(runtime["working_dir"], json!(f.path.join("linked/.hack")));
    }
}

#[test]
fn linked_mux_health_requires_matching_owner_and_windows_without_disclosing_the_token() {
    let (f, journal, _) = fixture();
    let mut doc: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    let row = &mut doc["entries"][0];
    row["backend"] = "tmux".into();
    row["sessionName"] = "demo-session".into();
    row["definitionHash"] = "example-hash".into();
    row["processes"][0]["panePid"] = json!(std::process::id());
    fs::write(&journal, doc.to_string()).unwrap();
    let script = r#"
dir=${0%/*}
test -z "${PROJECT_VALUE+x}"
test "$1" = -u
shift
case "$1" in
list-sessions) printf '$9\t71\t1220023410\t2\tdemo-session\t%s/linked\n' "$dir";;
show-options) test "$4" = '$9'; exit 1;;
show-environment) test "$3" = '$9'; echo HACK_LIFECYCLE_OWNER_TOKEN=example-owner-only;;
list-windows) test "$3" = '$9'; printf 'main\nweb\n';;
*) echo unexpected >> "$dir/replay";exit 17;;
esac"#;
    f.script("tmux", script);
    let healthy = query(&f);
    assert_eq!(healthy["backend"], "tmux");
    assert_eq!(healthy["ownership"], "owned-healthy");
    assert!(
        healthy["observedPids"]
            .as_array()
            .unwrap()
            .contains(&json!(std::process::id()))
    );
    assert!(healthy["liveCpuTimeMs"].is_number());
    assert!(healthy["liveRssBytes"].is_number());
    assert!(healthy["elapsedMs"].is_number());
    f.script("tmux", &script.replace("web", "other"));
    assert_eq!(query(&f)["ownership"], "owned-stale");
    f.script(
        "tmux",
        &script.replace("test \"$4\" = '$9'; exit 1", "echo different"),
    );
    let foreign = query(&f);
    assert_eq!(foreign["ownership"], "foreign");
    assert!(foreign["liveCpuTimeMs"].is_null());
    assert_eq!(foreign["observedPids"], json!([]));
    assert_eq!(foreign["attention"], "ownership_unverified");
    f.script(
        "tmux",
        "echo 'no server running on /tmp/isolated' >&2; exit 1",
    );
    assert_eq!(query(&f)["ownership"], "absent");
    f.script("tmux", "echo 'permission denied' >&2; exit 1");
    assert_eq!(query(&f)["ownership"], "unknown");
    f.script("tmux", script);
    doc["entries"][0]
        .as_object_mut()
        .unwrap()
        .remove("ownershipToken");
    fs::write(&journal, doc.to_string()).unwrap();
    assert_eq!(query(&f)["ownership"], "legacy-owned");
    f.script("tmux", &script.replace("/linked", "/different"));
    assert_eq!(query(&f)["ownership"], "foreign");
}

#[test]
fn a_replaced_mux_server_cannot_lend_liveness_to_a_previous_receipt() {
    let (f, journal, _) = fixture();
    let mut doc: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    doc["entries"][0]["backend"] = "tmux".into();
    doc["entries"][0]["definitionHash"] = "test".into();
    fs::write(&journal, doc.to_string()).unwrap();
    f.script(
        "tmux",
        r#"
dir=${0%/*}
test "$1" = -u
shift
case "$1" in
list-sessions) server=71; if test -e "$dir/changed"; then server=72; fi
printf '$5\t%s\t1220023410\t1\tdemo.session\t/root\n' "$server";;
show-options) echo example-owner-only;;
list-windows) : > "$dir/changed"; echo web;;
*) exit 18;;
esac"#,
    );
    assert_eq!(query(&f)["ownership"], "unknown");
}
