mod common;

use common::Fixture;
use serde_json::Value;
use std::fs;

fn fixture() -> Fixture {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        br#"{"schema_version":1,"name":"preview","services":{"web":{"image":"example/web:1"}}}"#,
    )
    .unwrap();
    f.script("docker", "touch touched; exit 75");
    f.script("hack-cli-compat", "exit 79");
    f
}
fn compiler_protocol(f: &Fixture) {
    f.script(
        "hack-config-compiler",
        &format!(
            "test \"$1\" = --protocol\nprintf '%s' '{}'",
            hack_config_compiler::protocol()
        ),
    );
}

fn refusal(f: &Fixture, engine: &str, args: &[&str]) -> Value {
    let out = f
        .cmd()
        .env("HACK_RUNTIME_BACKEND", engine)
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{engine} {args:?}: {out:?}");
    assert!(!f.path.join("touched").exists());
    assert!(out.stderr.is_empty(), "{out:?}");
    let json: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["ok"], false);
    json["error"].clone()
}

#[test]
fn refusal_of_a_targeted_restart_precedes_platform_and_runtime_setup() {
    let f = fixture();
    for engine in ["compose", "native"] {
        let error = refusal(&f, engine, &["restart", "--env", "dev", "private-name"]);
        assert_eq!(error["code"], "E_NATIVE_PROJECT_UNSUPPORTED");
        assert!(!error.to_string().contains("private-name"));
        assert!(error["message"].as_str().unwrap().contains("whole project"));
        let error = refusal(&f, engine, &["up", "--offline", "--refresh-images"]);
        assert_eq!(error["code"], "E_USAGE");
    }
}

#[test]
fn missing_start_requires_positive_evidence_of_absence() {
    let f = fixture();
    for command in ["down", "logs", "ps"] {
        let error = refusal(&f, "compose", &[command, "--branch", "feature/work"]);
        assert_eq!(error["code"], "E_PROJECT_NOT_FOUND");
        assert_eq!(error["detail"]["reason"], "not_started");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("up --branch feature/work")
        );
    }
    let error = refusal(
        &f,
        "compose",
        &["down", "--env", "hidden", "--profile", "demo"],
    );
    assert_eq!(error["code"], "E_USAGE");
    assert!(!error.to_string().contains("hidden"));
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("--env and --profile")
    );
    let root = f.path.join(".hack/.internal/native-compose");
    fs::create_dir_all(&root).unwrap();
    let out = f
        .cmd()
        .env("HACK_RUNTIME_BACKEND", "compose")
        .args(["ps", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(79), "{out:?}");
    assert!(!f.path.join("touched").exists());
    assert!(root.is_dir());
}

#[cfg(target_os = "linux")]
#[test]
fn debug_keeps_native_preflight_in_rust_before_launch() {
    let f = fixture();
    for (args, code) in [
        (&["up", "-d"][..], "E_UNSUPPORTED_PLATFORM"),
        (&["restart"], "E_NATIVE_PROJECT_UNSUPPORTED"),
        (&["ps"], "E_NATIVE_PROJECT_UNSUPPORTED"),
    ] {
        let out = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "native")
            .env("HACK_DEBUG", "true")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stderr.is_empty());
        let document: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(document["error"]["code"], code);
    }
    assert!(!f.path.join("touched").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn native_linux_preflight_does_not_require_any_adjacent_program() {
    let f = fixture();
    fs::remove_file(f.path.join("hack-cli-compat")).unwrap();
    let error = refusal(&f, "native", &["up", "-d"]);
    assert_eq!(error["code"], "E_UNSUPPORTED_PLATFORM");
    for args in [
        &["restart"][..],
        &["down", "--recover"],
        &["logs", "web"],
        &["ps"],
    ] {
        let error = refusal(&f, "native", args);
        assert_eq!(error["code"], "E_NATIVE_PROJECT_UNSUPPORTED");
        assert!(error["message"].as_str().unwrap().contains("on macOS only"));
    }
    for command in ["exec", "run"] {
        let out = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "native")
            .args([command, "web", "--", "do-not-launch"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("E_NATIVE_PROJECT_UNSUPPORTED"));
    }
    assert!(!f.path.join("touched").exists());
}

fn marked(f: &Fixture) -> (std::path::PathBuf, Value) {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let root = f.path.join("state");
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let path = root.join("projects.json");
    let item = serde_json::json!({
       "version":1,"autostartGlobal":{"paused":true},"projects":[{
         "id":"demo","name":"preview","repoRoot":f.path,"projectDir":f.path.join(".hack"),
         "projectDirName":".hack","createdAt":"2026-01-01T00:00:00Z",
         "autostart":{"branch":null,"paused":false,"lastAttemptBootId":"previous","lastResult":null,"future":[1,2]}
       }]
    });
    let data = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    serde_json::to_writer(data, &item).unwrap();
    (path, item)
}
fn manual(f: &Fixture) -> std::process::Command {
    let mut cmd = f.cmd();
    cmd.env("HACK_HOME", f.path.join("state"))
        .env("HACK_RUNTIME_BACKEND", "compose");
    cmd
}

#[test]
fn only_the_named_registration_can_change_and_its_other_fields_survive() {
    let f = fixture();
    let (path, mut state) = marked(&f);
    for (args, code, pause) in [
        (
            &["down", "--branch", "other"][..],
            "E_PROJECT_NOT_FOUND",
            false,
        ),
        (&["restart", "web"], "E_NATIVE_PROJECT_UNSUPPORTED", false),
        (&["up", "--always"], "E_CONFIG_INVALID", false),
        (
            &["down", "--service", "web"],
            "E_NATIVE_PROJECT_UNSUPPORTED",
            false,
        ),
        (&["down"], "E_PROJECT_NOT_FOUND", true),
        (&["up", "--target", "bad"], "E_USAGE", true),
        (&["up", "--always"], "E_CONFIG_INVALID", true),
        (&["up", "--target", "local"], "E_USAGE", false),
    ] {
        let out = manual(&f).args(args).arg("--json").output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?} {out:?}");
        let error: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(error["error"]["code"], code, "{args:?}: {error}");
        state["projects"][0]["autostart"]["paused"] = pause.into();
        let got: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(got, state, "{args:?}");
        assert!(!path.with_extension("json.lock").exists());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn replacing_the_marker_while_waiting_for_the_writer_never_replays_down() {
    race_stop(Interleave::Marker);
}

#[cfg(target_os = "linux")]
#[test]
fn a_new_store_while_waiting_for_the_writer_never_reports_empty_or_removes_data() {
    race_stop(Interleave::Store);
}

#[test]
fn a_registered_project_never_inherits_the_callers_store_or_pause_marker() {
    let f = fixture();
    let (path, mut state) = marked(&f);
    let target = f.path.join("sibling");
    let store = f.path.join(".hack/.internal/native-compose");
    fs::create_dir_all(&store).unwrap();
    fs::write(store.join("retain"), b"caller").unwrap();
    fs::create_dir_all(target.join(".hack")).unwrap();
    fs::copy(
        f.path.join(".hack/hack.config.json"),
        target.join(".hack/hack.config.json"),
    )
    .unwrap();
    let mut caller = state["projects"][0].clone();
    caller["id"] = "caller".into();
    caller["name"] = "caller".into();
    // The caller and selected checkout are allowed to be nested. Its marker
    // must never be treated as the selected registration.
    state["projects"][0]["repoRoot"] = serde_json::json!(target);
    state["projects"][0]["projectDir"] = serde_json::json!(target.join(".hack"));
    state["projects"].as_array_mut().unwrap().push(caller);
    fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let out = manual(&f)
        .args(["down", "--project", "PreVIEW", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["code"],
        "E_PROJECT_NOT_FOUND"
    );
    state["projects"][0]["autostart"]["paused"] = true.into();
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(),
        state
    );
    assert_eq!(fs::read(store.join("retain")).unwrap(), b"caller");
    assert!(!f.path.join("touched").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn renaming_the_registration_while_down_waits_does_not_publish_or_replay() {
    race_stop(Interleave::Rename);
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, PartialEq)]
enum Interleave {
    Marker,
    Store,
    Receipt,
    Rename,
}

#[cfg(target_os = "linux")]
fn race_stop(event: Interleave) {
    let new_store = event == Interleave::Store;
    use std::{
        ffi::CString,
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::fs::OpenOptionsExt,
        },
        process::Stdio,
    };
    let f = fixture();
    let (path, mut other) = marked(&f);
    let vacant = (event == Interleave::Receipt).then(|| empty_receipt(&f));
    let lock = path.with_extension("json.lock");
    let receipt = format!("{}\n", std::process::id());
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&lock)
        .unwrap();
    fs::write(&lock, &receipt).unwrap();
    // Observe the blocked reader's first open of this live receipt. It
    // occurs after selection and before the locked registry reread.
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
    assert!(fd >= 0);
    let events = unsafe { OwnedFd::from_raw_fd(fd) };
    let name = CString::new(lock.as_os_str().as_encoded_bytes()).unwrap();
    assert!(
        unsafe { libc::inotify_add_watch(events.as_raw_fd(), name.as_ptr(), libc::IN_OPEN) } >= 0
    );
    let child = manual(&f)
        .args(if event == Interleave::Rename {
            &["down", "--json", "--project", "preview"][..]
        } else if new_store || vacant.is_some() {
            &["down", "--json", "--remove-data", "--yes"][..]
        } else {
            &["down", "--json"]
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut watch = libc::pollfd {
        fd: events.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let seen = unsafe { libc::poll(&mut watch, 1, 5000) };
    let store = f.path.join(".hack/.internal/native-compose");
    if let Some(path) = &vacant {
        // Identical contents in a different inode are a different receipt.
        let old = path.with_extension("old");
        fs::rename(path, &old).unwrap();
        fs::copy(old, path).unwrap();
        other["projects"][0]["autostart"]["paused"] = true.into();
    } else if new_store {
        fs::create_dir_all(&store).unwrap();
        fs::write(store.join("retain"), b"unchanged").unwrap();
        other["projects"][0]["autostart"]["paused"] = true.into();
    } else {
        if event == Interleave::Rename {
            other["projects"][0]["name"] = "new-name".into();
        } else {
            other["projects"][0]["autostart"]["lastAttemptBootId"] = "concurrent".into();
        }
        fs::write(&path, serde_json::to_vec(&other).unwrap()).unwrap();
    }
    assert_eq!(fs::read_to_string(&lock).unwrap(), receipt);
    fs::remove_file(&lock).unwrap();
    let out = child.wait_with_output().unwrap();
    if new_store {
        assert_eq!(fs::read(store.join("retain")).unwrap(), b"unchanged");
    }
    assert_eq!(seen, 1, "{out:?}");
    assert_ne!(watch.revents & libc::POLLIN, 0);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["code"],
        "E_LIFECYCLE_FAILED"
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap(),
        other
    );
    assert!(!f.path.join("touched").exists());
}

#[test]
fn an_empty_store_does_not_authorize_or_perform_removal() {
    let f = fixture();
    let store = f.path.join(".hack/.internal/native-compose");
    assert_eq!(
        refusal(&f, "compose", &["down", "--remove-data"])["code"],
        "E_INTERACTIVE_REQUIRED"
    );
    let run = || {
        f.cmd()
            .env("HACK_RUNTIME_BACKEND", "compose")
            .args(["down", "--remove-data", "--yes", "--json"])
            .output()
            .unwrap()
    };
    let out = run();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        serde_json::json!({
            "ok":true,"data":{"status":"not_started","composeProject":null,"removedVolumes":[],"absentVolumes":[],"dataRetained":false}
        })
    );
    assert!(!store.exists());
    fs::create_dir_all(&store).unwrap();
    fs::write(store.join("retain"), b"unchanged").unwrap();
    let out = run();
    assert_eq!(out.status.code(), Some(79), "{out:?}");
    assert_eq!(fs::read(store.join("retain")).unwrap(), b"unchanged");
    assert!(!f.path.join("touched").exists());
}

#[test]
fn missing_start_reports_the_invalid_field_without_leaking_its_value() {
    let f = fixture();
    let path = f.path.join(".hack/hack.config.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    doc["extra"] = "private-fixture-value".into();
    fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    let error = refusal(&f, "compose", &["ps", "--branch", "qa"]);
    let lines = error["message"].as_str().unwrap();
    let diagnostics = error["detail"]["diagnostics"].as_array().unwrap();
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0]["pointer"], "/extra");
    assert!(lines.ends_with("then run hack up --branch qa."));
    assert_eq!(diagnostics[0]["document"], "project");
    assert!(!error.to_string().contains("private-fixture-value"));
    assert!(!f.path.join(".hack/.internal/native-compose").exists());
}

#[path = "common/repository.rs"]
mod repository;

#[test]
fn saved_start_lookup_is_scoped_to_the_checked_out_tree_and_exact_branch() {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    let f = Fixture::new();
    let primary = f.path.join("primary");
    let linked = f.path.join("topic");
    fs::create_dir_all(primary.join(".hack")).unwrap();
    fs::write(
        primary.join(".hack/hack.project.json"),
        br#"{"schema_version":1,"name":"demo","services":{"web":{"image":"example/web:1"}}}"#,
    )
    .unwrap();
    for args in [
        &["init", "-q"][..],
        &["add", ".hack/hack.project.json"],
        &["commit", "-qm", "fixture"],
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
        ],
    ] {
        repository::git(&primary, args);
    }
    f.script("docker", "exit 77");
    f.script("hack-cli-compat", "exit 79");
    let run = |root: &std::path::Path, branch: &str| {
        f.cmd()
            .current_dir(root)
            .env("HACK_RUNTIME_BACKEND", "compose")
            .args([
                "down",
                "--remove-data",
                "--yes",
                "--branch",
                branch,
                "--json",
            ])
            .output()
            .unwrap()
    };
    let occupied = |root: &std::path::Path| {
        let root = root.canonicalize().unwrap();
        let store = root.join(".hack/.internal/native-compose");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&store)
            .unwrap();
        let ignore = store.join(".gitignore");
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&ignore)
            .unwrap();
        fs::write(&ignore, b"*\n").unwrap();
        let m = root.metadata().unwrap();
        let identity = serde_json::to_vec(&(root, m.dev(), m.ino(), "qa")).unwrap();
        let dir = store.join(format!(
            "{:x}",
            hack_runtime_core::Hex(Sha256::digest(identity))
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        fs::write(dir.join("retain"), b"same").unwrap();
        dir
    };
    let saved = occupied(&primary);
    let out = run(&linked, "qa");
    assert!(out.status.success(), "{out:?}");
    assert!(!linked.join(".hack/.internal/native-compose").exists());
    let second = occupied(&linked);
    for (root, instance) in [(&primary, saved), (&linked, second)] {
        let out = run(root, "qa");
        assert_eq!(out.status.code(), Some(79), "{out:?}");
        let out = run(root, "QA");
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"]["status"],
            "not_started"
        );
        assert_eq!(fs::read(instance.join("retain")).unwrap(), b"same");
        fs::write(instance.parent().unwrap().join(".gitignore"), b"!\n").unwrap();
        let out = run(root, "unrelated");
        assert_eq!(out.status.code(), Some(79), "{out:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_replaced_empty_receipt_cannot_confirm_data_removal_after_a_wait() {
    race_stop(Interleave::Receipt);
}

fn empty_receipt(f: &Fixture) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    let root = f.path.canonicalize().unwrap();
    let id = |path: &std::path::Path| {
        let m = path.metadata().unwrap();
        serde_json::json!({"dev":m.dev(),"ino":m.ino()})
    };
    let mut checkout = id(&root);
    let instance = format!(
        "{:x}",
        hack_runtime_core::Hex(Sha256::digest(
            serde_json::to_vec(&(
                &root,
                &checkout["dev"],
                &checkout["ino"],
                Option::<String>::None
            ))
            .unwrap()
        ))
    );
    checkout["projectDirectory"] = id(&root.join(".hack"));
    checkout["gitMarker"] = Value::Null;
    let store = root.join(".hack/.internal/native-compose");
    let path = store.join(&instance);
    for name in ["generations", "leases"] {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path.join(name))
            .unwrap();
    }
    let create = |path: &std::path::Path, bytes: &[u8]| {
        use std::io::Write;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap()
            .write_all(bytes)
            .unwrap();
    };
    create(&store.join(".gitignore"), b"*\n");
    let mut owner = [0; 16];
    getrandom::fill(&mut owner).unwrap();
    let state = serde_json::json!({"version":1,"identity":{"checkoutRoot":root,"repositoryRoot":root,
        "instance":null,"instanceId":instance,"ownerToken":format!("{:x}",hack_runtime_core::Hex(owner)),
        "composeProject":format!("hack-nc-{}",&instance[..32])},"checkout":checkout,"current":null,
        "beforeHooks":null,"pending":null,"stopped":true});
    let receipt = path.join("receipt.json");
    create(&receipt, &serde_json::to_vec(&state).unwrap());
    receipt
}

#[test]
fn an_empty_receipt_does_not_authorize_a_retry_of_a_hook() {
    let f = fixture();
    let path = empty_receipt(&f);
    let run = || {
        manual(&f)
            .args(["down", "--remove-data", "--yes", "--json"])
            .output()
            .unwrap()
    };
    let out = run();
    assert!(out.status.success(), "{out:?}");
    assert!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["data"]["composeProject"]
            .as_str()
            .unwrap()
            .starts_with("hack-nc-")
    );
    let mut receipt: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut token = [0; 16];
    getrandom::fill(&mut token).unwrap();
    receipt["beforeHooks"] =
        serde_json::json!({"phase":"before","token":format!("{:x}",hack_runtime_core::Hex(token))});
    let bytes = serde_json::to_vec(&receipt).unwrap();
    fs::write(&path, &bytes).unwrap();
    let out = run();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"]["code"],
        "E_LIFECYCLE_FAILED"
    );
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert!(!f.path.join("touched").exists());
}

#[test]
fn compose_readiness_refuses_before_launch_and_matches_validation() {
    let f = fixture();
    compiler_protocol(&f);
    let tcp = serde_json::json!({"kind":"tcp","port":5432,"interval":"1000ms","timeout":"2000ms","retries":3});
    let http = serde_json::json!({"kind":"http","port":3000,"path":"/omitted","interval":"1000ms","timeout":"2000ms","retries":3});
    let doc = serde_json::json!({"schema_version":1,"name":"preview","services":{
        "web":{"image":"example/web:1","readiness":http},
        "api":{"image":"example/api:1","readiness":tcp}},
        "jobs":{"first":{"image":"example/seed:1","command":{"exec":["true"]},"readiness":tcp}}});
    fs::write(f.path.join(".hack/hack.config.json"), doc.to_string()).unwrap();
    let out = f
        .cmd()
        .env("HACK_RUNTIME_BACKEND", "compose")
        .args(["config", "validate", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let validation: Value = serde_json::from_slice(&out.stdout).unwrap();
    let issues = validation["compose_start"]["unsupported"]
        .as_array()
        .unwrap();
    assert_eq!(issues.len(), 3);
    assert_eq!(issues[0]["pointer"], "/services/api/readiness/kind");
    assert_eq!(issues[1]["value"], "http");
    assert_eq!(issues[2]["workload_kind"], "job");
    for args in [&["up", "-d"][..], &["restart"]] {
        let error = refusal(&f, "compose", args);
        assert_eq!(error["code"], "E_NATIVE_PROJECT_UNSUPPORTED");
        assert_eq!(error["detail"]["native_compose_render_refusal"], issues[0]);
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("Change /services/api/readiness to an exec check")
        );
        assert!(!error.to_string().contains("/omitted"));
    }
    assert!(!f.path.join(".hack/.internal").exists());
}

#[test]
fn before_hooks_publish_intent_keep_stdin_and_stop_at_the_first_failure() {
    use std::{io::Write, process::Stdio};
    let f = fixture();
    let dir = f.path.join(".hack");
    let doc = serde_json::json!({"schema_version":1,"name":"preview","services":{"web":{"image":"example/web:1"}},
    "host":{"up":{"before":[
        {"name":"prepare","command":{"exec":["verify-hook","two words"]},"environment":{"LITERAL":{"literal":"fixed"},"UNUSED":{"unset":true}}},
        {"name":"never","command":{"shell":"touch touched"}}
    ]}}});
    fs::write(dir.join("hack.config.json"), doc.to_string()).unwrap();
    f.script(
        "verify-hook",
        r#"
test "$1" = "two words"
test "$LITERAL" = fixed
test -z "${UNUSED+x}${HACK_ENV_SECRET_KEY+x}${HACK_AUTOSTART_PROJECT_ID+x}"
grep -q '"phase":"before"' .hack/.internal/native-compose/*/receipt.json
read -r line
test "$line" = input
echo started >> calls
printf 'progress\n'
printf 'detail\nHACK_HINT: finish setup\nlast line\n' >&2
exit 80"#,
    );
    let mut child = f
        .cmd()
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env("HACK_ENV_SECRET_KEY", "SYNTHETIC")
        .env("HACK_AUTOSTART_PROJECT_ID", "unused")
        .env("UNUSED", "inherited")
        .args(["up", "-d", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"input\n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(80), "{out:?}");
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(reply["error"]["code"], "E_LIFECYCLE_HUMAN_REQUIRED");
    assert_eq!(
        reply["error"]["detail"],
        serde_json::json!({"phase":"before","exitCode":80,"retryable":false,"humanActionRequired":true,"hint":"finish setup"})
    );
    assert!(!reply.to_string().contains("last line"));
    assert!(String::from_utf8(out.stderr).unwrap().contains("progress"));
    let entry = fs::read_dir(dir.join(".internal/native-compose"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.join("receipt.json").exists())
        .unwrap();
    let record: Value =
        serde_json::from_slice(&fs::read(entry.join("receipt.json")).unwrap()).unwrap();
    assert!(
        record["beforeHooks"].is_null()
            && record["pending"].is_null()
            && record["current"].is_null()
    );
    assert!(!entry.join("mutation.lock").exists());
    assert_eq!(
        fs::read_to_string(f.path.join("calls")).unwrap(),
        "started\n"
    );
    assert!(!f.path.join("touched").exists());
}

#[test]
fn uncertain_before_hooks_keep_the_receipt_and_never_replay() {
    use std::{
        process::Stdio,
        thread,
        time::{Duration, Instant},
    };
    let f = fixture();
    let wait = |path: &str| {
        let end = Instant::now() + Duration::from_secs(8);
        while !f.path.join(path).exists() {
            assert!(Instant::now() < end, "timeout waiting for {path}");
            thread::sleep(Duration::from_millis(20));
        }
    };
    for cancel in [false, true] {
        let dir = f.path.join(".hack");
        let script = if cancel {
            "echo once >> calls; exec sleep 6"
        } else {
            r#"(i=0; while test ! -e release && test "$i" -lt 100; do sleep 0.05; i=$((i+1)); done; touch finished) </dev/null >/dev/null 2>&1 & echo once >> calls"#
        };
        let doc = serde_json::json!({"schema_version":1,"name":"preview","services":{"web":{"image":"example/web:1"}},
        "host":{"up":{"before":[{"name":"setup","command":{"shell":script}},{"name":"never","command":{"shell":"touch touched"}}]}}});
        fs::write(dir.join("hack.config.json"), doc.to_string()).unwrap();
        let branch = if cancel { "cancel" } else { "descendant" };
        let child = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "compose")
            .args(["up", "-d", "--branch", branch, "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        wait("calls");
        if cancel {
            // The test owns the unreaped CLI child. Signal only that PID.
            assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        }
        let out = child.wait_with_output().unwrap();
        if cancel {
            assert_eq!(out.status.code(), Some(143), "{out:?}");
        } else {
            fs::write(f.path.join("release"), "").unwrap();
            wait("finished");
            assert_eq!(out.status.code(), Some(1), "{out:?}");
            let response: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(response["error"]["code"], "E_LIFECYCLE_FAILED");
        }
        for action in ["up", "restart"] {
            let err = refusal(&f, "compose", &[action, "--branch", branch]);
            assert_eq!(err["code"], "E_LIFECYCLE_FAILED", "{err}");
            assert!(err["message"].as_str().unwrap().contains("without replay"));
        }
        assert_eq!(fs::read_to_string(f.path.join("calls")).unwrap(), "once\n");
        fs::remove_file(f.path.join("calls")).unwrap();
    }
}

#[test]
fn invalid_endpoint_and_binding_inputs_never_reach_hooks_or_engine() {
    let f = fixture();
    for (name, value, expected) in [
        (
            "MISSING",
            serde_json::json!({"env_ref":"UNDEFINED_HERE"}),
            false,
        ),
        (
            "LOCAL",
            serde_json::json!({"endpoint":{"kind":"service","name":"web","protocol":"http","port":8080}}),
            false,
        ),
        (
            "not/~valid\n",
            serde_json::json!({"literal":"never-print-this"}),
            true,
        ),
    ] {
        let doc = serde_json::json!({"schema_version":1,"name":"preview","services":{"web":{"image":"example/web:1"}},
           "host":{"up":{"before":[{"name":"prepare","command":{"shell":"touch touched"},"environment":{(name):value}}]}}});
        fs::write(f.path.join(".hack/hack.config.json"), doc.to_string()).unwrap();
        for args in [&["up", "-d"][..], &["restart"][..]] {
            let err = refusal(&f, "compose", args);
            assert_eq!(err["code"], "E_CONFIG_INVALID", "{err}");
            assert!(!err.to_string().contains("never-print-this"));
            let message = err["message"].as_str().unwrap();
            if expected {
                assert_eq!(err["detail"]["reason"], "environment_name_not_portable");
                assert!(
                    message.contains(r#""not/~valid\u{a}" at "/host/up/before/0/environment""#),
                    "{message}"
                );
            } else {
                assert!(
                    message.starts_with("Native execution inputs are invalid"),
                    "{message}"
                );
                assert!(err.get("detail").is_none());
            }
        }
    }
}

#[test]
fn entrypoint_without_an_explicit_image_command_identifies_the_workload() {
    let f = fixture();
    for section in ["services", "jobs"] {
        let mut doc = serde_json::json!({"schema_version":1,"name":"preview",
        "services":{"db":{"image":"example/db:1"}}});
        doc[section]["web"] =
            serde_json::json!({"image":"example/web:1","entrypoint":{"exec":["tool"]}});
        fs::write(f.path.join(".hack/hack.config.json"), doc.to_string()).unwrap();
        let err = refusal(&f, "compose", &["up", "-d"]);
        let problem = &err["detail"]["native_compose_render_refusal"];
        assert_eq!(problem["code"], "E_COMPOSE_IMAGE_COMMAND_OWNER", "{err}");
        assert_eq!(problem["pointer"], format!("/{section}/web"));
    }
}

#[test]
fn authored_metadata_never_passes_a_provider_reference_as_a_secret_flag() {
    let f = fixture();
    compiler_protocol(&f);
    let dir = f.path.join(".hack");
    f.script("op", "touch touched; exit 72");
    let data = "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    DEMO: {ref: op://fixture/alpha/text}\n";
    fs::write(dir.join("hack.env.default.yaml"), data).unwrap();
    for (args, code) in [
        (&["config", "plan"][..], "E_CONFIG_METADATA"),
        (&["up", "-d"][..], "E_CONFIG_INVALID"),
        (&["restart"][..], "E_CONFIG_INVALID"),
    ] {
        let err = refusal(&f, "compose", args);
        assert_eq!(err["code"], code, "{err}");
        assert!(!err.to_string().contains("op://"));
    }
    assert!(!dir.join(".internal/native-compose").exists());
}

#[test]
fn missing_or_changed_managed_inputs_do_not_publish_a_generation() {
    let f = fixture();
    let dir = f.path.join(".hack");
    let layer = dir.join("hack.env.default.yaml");
    f.script("op", "touch touched; exit 72");
    f.script(
        "docker",
        r#"
echo "$1" >> calls
test "$1" = info || exit 79
if [ -f change ]; then echo '    AFTER: changed' >> .hack/hack.env.default.yaml;fi
test ! -f offline || exit 74
echo '"fixture-engine"'
"#,
    );
    let fail = || {
        let out = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "compose")
            .env(
                "DOCKER_HOST",
                format!("unix://{}", f.path.join("private.sock").display()),
            )
            .args(["up", "-d", "--json"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(!f.path.join("touched").exists());
        assert!(out.stderr.is_empty(), "{out:?}");
        let output: Value = serde_json::from_slice(&out.stdout).unwrap();
        let err = output["error"].clone();
        let store = dir.join(".internal/native-compose");
        let owner = fs::read_dir(store)
            .unwrap()
            .filter_map(Result::ok)
            .find(|entry| entry.file_name().len() == 64)
            .unwrap()
            .path();
        let saved: Value =
            serde_json::from_slice(&fs::read(owner.join("receipt.json")).unwrap()).unwrap();
        assert!(saved["pending"].is_null() && saved["current"].is_null());
        let generations = owner.join("generations");
        assert!(!generations.exists() || fs::read_dir(generations).unwrap().next().is_none());
        assert!(!owner.join("mutation.lock").exists());
        err
    };
    let write = |contents: &str| {
        fs::write(&layer,format!("version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    DEMO: {contents}\n")).unwrap()
    };
    write("{secure: SYNTHETIC}");
    fs::write(f.path.join("offline"), "").unwrap();
    let offline = fail();
    assert_eq!(offline["code"], "E_COMPOSE_FAILED");
    assert!(
        offline["message"]
            .as_str()
            .unwrap()
            .contains("Docker daemon"),
        "{offline}"
    );
    fs::remove_file(f.path.join("offline")).unwrap();
    let unavailable = fail();
    assert_eq!(unavailable["code"], "E_COMPOSE_FAILED", "{unavailable}");
    assert!(
        unavailable["message"]
            .as_str()
            .unwrap()
            .contains("Values omitted"),
        "{unavailable}"
    );
    write("{ref: op://fixture/alpha/text}\n  web:\n    DEMO: local");
    let source = fail();
    assert_eq!(source["code"], "E_ENV_SOURCE_UNAVAILABLE", "{source}");
    assert!(!source.to_string().contains("op://"));
    write("ordinary");
    fs::write(f.path.join("change"), "").unwrap();
    assert_eq!(fail()["code"], "E_CONFIG_INVALID");
    assert_eq!(
        fs::read_to_string(f.path.join("calls")).unwrap(),
        "info\n".repeat(4)
    );
}

/// A Linux host has no shared Native pool. With a complete bundle, a project
/// that the Direct VM cannot take must stop after the runtime's own answer. The
/// stub runtime records each request, and other engines leave a marker.
#[cfg(target_os = "linux")]
#[test]
fn a_linux_direct_host_never_falls_through_to_the_pool_or_compose() {
    let f = Fixture::new();
    // Keep the project apart from the bundle and the native home.
    let project = f.path.join("app");
    let dir = project.join(".hack");
    fs::create_dir_all(&dir).unwrap();
    let root = f.path.display();
    fs::write(
        dir.join("hack.config.json"),
        br#"{"name":"preview","runtime":{"engine":"native"}}"#,
    )
    .unwrap();
    let compose = |volume: &str| {
        fs::write(
            dir.join("docker-compose.yml"),
            format!("services:\n  web:\n    image: example/web:1\n{volume}"),
        )
        .unwrap()
    };
    compose("    volumes: [data:/data]\nvolumes:\n  data: {}\n");
    f.script("docker", &format!("touch {root}/docker-called; exit 75"));
    f.script(
        "hack-cli-compat",
        &format!("touch {root}/compat-called; exit 79"),
    );
    let other = || ["docker-called", "compat-called"].map(|name| f.path.join(name).exists());
    let native = |args: &[&str]| {
        let out = f
            .cmd()
            .current_dir(&project)
            .env("HACK_NATIVE_HOME", f.path.join("n"))
            .env("HACK_NATIVE_SHARED_SOURCE", "1")
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(other(), [false, false], "{args:?}: {out:?}");
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(reply["ok"], false);
        reply["error"].clone()
    };
    // Without a runtime bundle, keep the ordinary platform refusal.
    let error = native(&["up", "-d"]);
    assert_eq!(error["code"], "E_UNSUPPORTED_PLATFORM");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("supports Apple Silicon macOS only"));

    f.script(
        "hack-native",
        &format!(
            r#"echo "$3 $4 ${{5:-}}" >> {root}/native-calls
case "$4" in
  prepare-home) mkdir -p -m 700 "$2"; echo '{{"prepared":true}}' ;;
  project) cat >/dev/null; [ "$5" = check ] || exit 2; echo '{{"eligible":false}}' ;;
  *) exit 2 ;;
esac"#
        ),
    );
    for helper in ["hack-vmm", "hack-image-store", "hack-vm-agent"] {
        f.script(helper, "exit 2");
    }
    // A text command that needs an explicit branch must never send the user
    // to a different engine. Resolve that before preparing a Native home.
    let git = project.join(".git");
    fs::write(&git, "gitdir: ../.git/worktrees/topic\n").unwrap();
    for args in [&["up", "-d"][..], &["restart"], &["down"]] {
        let out = f
            .cmd()
            .current_dir(&project)
            .env("HACK_NATIVE_HOME", f.path.join("n"))
            .env("HACK_NATIVE_SHARED_SOURCE", "1")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        let message = String::from_utf8(out.stderr).unwrap();
        assert!(message.contains("--branch <name>"), "{args:?}: {message}");
        assert!(!message.contains("Apple Silicon"));
        assert!(!message.contains("HACK_RUNTIME_BACKEND=compose"));
        assert_eq!(other(), [false, false]);
        assert!(!f.path.join("native-calls").exists());
        assert!(!dir.join(".internal").exists());
    }
    fs::remove_file(git).unwrap();
    // A pull needs no hypervisor, so this reaches eligibility on every runner.
    let mut commands = vec![&["pull"][..]];
    if hack_vmm::host::require_direct_host().is_ok() {
        commands.push(&["up", "-d"]);
    }
    for args in commands {
        let calls = f.path.join("native-calls");
        let _ = fs::remove_file(&calls);
        let error = native(args);
        assert_eq!(error["code"], "E_UNSUPPORTED_PLATFORM", "{args:?}: {error}");
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("shared Native VM"), "{args:?}: {message}");
        assert_eq!(
            fs::read_to_string(&calls).unwrap(),
            "direct-vmm prepare-home --json\ndirect-vmm project check\n",
            "{args:?}"
        );
    }
    let error = native(&["up", "--offline", "--refresh-images"]);
    assert_eq!(error["code"], "E_USAGE");

    // A platform for another CPU gets the same advice as preflight, before the
    // runtime or the hypervisor is asked for anything.
    let (own, other_cpu) = if cfg!(target_arch = "x86_64") {
        ("linux/amd64", "linux/arm64")
    } else {
        ("linux/arm64", "linux/amd64")
    };
    compose(&format!("    platform: {other_cpu}\n"));
    let _ = fs::remove_file(f.path.join("native-calls"));
    let error = native(&["up", "-d"]);
    assert_eq!(error["code"], "E_UNSUPPORTED_PLATFORM");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("Service web") && message.contains(&format!("other than {own}")));
    assert!(!f.path.join("native-calls").exists());

    // An inactive profile does not start, so it cannot refuse the others.
    compose(&format!(
        "  tools:\n    image: example/tools:1\n    platform: {other_cpu}\n    profiles: [tools]\n"
    ));
    let advice = |args: &[&str]| {
        native(args)["message"]
            .as_str()
            .unwrap()
            .contains("Service tools")
    };
    assert!(!advice(&["up", "-d"]));
    assert!(advice(&["up", "-d", "--profile", "tools"]));
    assert!(advice(&["up", "-d", "--profile", "*"]));
    let out = f
        .cmd()
        .current_dir(&project)
        .env("HACK_NATIVE_HOME", f.path.join("n"))
        .env("COMPOSE_PROFILES", "tools")
        .args(["up", "-d", "--json"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Service tools"),
        "{out:?}"
    );

    // The bundled runtime can be named by path. It still has no pool to set up.
    for binary in [None, Some(f.path.join("hack-native"))] {
        let mut cmd = f.cmd();
        cmd.current_dir(&project)
            .env("HACK_NATIVE_HOME", f.path.join("n"))
            .args(["doctor", "--native-preflight", "--json"]);
        if let Some(path) = &binary {
            cmd.env("HACK_NATIVE_BINARY", path);
        }
        let out = cmd.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("direct_review_unavailable"),
            "{binary:?}: {out:?}"
        );
        assert!(!text.contains("Apple Silicon"), "{binary:?}: {text}");
    }

    // An explicit Compose choice still reaches its own handler.
    compose("");
    f.cmd()
        .current_dir(&project)
        .env("HACK_RUNTIME_BACKEND", "compose")
        .args(["up", "-d", "--json"])
        .output()
        .unwrap();
    assert!(other().contains(&true));
}
