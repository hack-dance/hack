//! Distinguish an unstarted project from an exact pending start at the
//! real CLI boundary, without admitting a guest or the compatibility handler.
use super::*;
use hack_runtime_core::{Candidate, Hex, provider::native_input};
use sha2::{Digest, Sha256};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

fn pending(root: &Path, home: &Path, branch: &str) -> std::path::PathBuf {
    let dir = root.join(".hack");
    let store = dir.join(".internal/native-authored-runs");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&store)
        .unwrap();
    let marker = store.join(".gitignore");
    fs::write(&marker, "*\n").unwrap();
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    let key = Hex(Sha256::digest(serde_json::to_vec(branch).unwrap()));
    let candidate = Candidate::discover_installed(home).unwrap();
    let namespace = candidate
        .plan_with_branch(root, Some(branch))
        .unwrap()
        .namespace;
    let input = json!({
        "request_version":1,
        "project":json!({"schema_version":1,"name":"example","services":{"web":{"image":"example/web:1"}}}).to_string(),
        "env_metadata":{"metadata_version":1,"overlay":null,"overlay_exists":false,"workloads":{"web":{}},"inactive_scopes":[]}
    });
    let review = native_input::review(
        &serde_json::to_vec(&input).unwrap(),
        &[],
        native_input::Scope {
            namespace: &namespace,
            run: &"a".repeat(32),
        },
    )
    .unwrap();
    let directories = [root, &dir, home].map(|path| {
        let meta = path.metadata().unwrap();
        json!({"dev":meta.dev(),"ino":meta.ino()})
    });
    let path = store.join(format!("{key:x}.start.json"));
    fs::write(&path, format!(
        r#"{{"scope":{{"projectRoot":{},"projectDir":{},"nativeHome":{},"branch":{},"directories":{}}},"record":{{"version":2,"kind":"native-authored-project-start","review":{}}}}}"#,
        json!(root), json!(dir), json!(home), json!(branch), json!(directories), serde_json::to_string(&review).unwrap()
    )).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

#[test]
fn a_reserved_start_cannot_authorize_exec_run_or_a_false_empty_stop() {
    let f = Fixture::new();
    let root = f.path.join("project");
    project(&root);
    let home = f.path.join("native");
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    f.script("hack-native", "touch invoked; exit 88");
    f.script("hack-cli-compat", "echo full >> handoffs; exit 74");
    let command = |op: &str, branch: &str| {
        let mut cmd = f.cmd();
        cmd.env("HACK_RUNTIME_BACKEND", "native")
            .env("HACK_NATIVE_HOME", &home)
            .args([op, "--branch", branch, "--path"])
            .arg(&root);
        cmd
    };
    let path = pending(&root, &home, "testing");
    let intent = fs::read(&path).unwrap();
    for (branch, status) in [("other", "not_started"), ("testing", "pending")] {
        let result = json_output(command("ps", branch).arg("--json").output().unwrap(), 0);
        assert_eq!(
            result,
            json!({"ok":true,"data":{
                "backend":"native","status":status,"items":[],"run":null,"phase":null
            }})
        );
        let text = command("ps", branch)
            .env("HACK_LOGGER", "plain")
            .arg("--wide")
            .output()
            .unwrap();
        assert!(text.status.success());
        assert_eq!(
            String::from_utf8(text.stdout)
                .unwrap()
                .contains("try: hack up"),
            status == "not_started"
        );
        let note = String::from_utf8(text.stderr).unwrap();
        assert!(note.starts_with("INFO: Native project"));
        assert_eq!(note.contains("has not reached Ready"), status == "pending");
        for (op, verb) in [("exec", "executed"), ("run", "run")] {
            let refused = command(op, branch)
                .args(["web", "--", "echo", "private-argument"])
                .output()
                .unwrap();
            assert_eq!(refused.status.code(), Some(1), "{refused:?}");
            assert!(refused.stdout.is_empty());
            let error = String::from_utf8(refused.stderr).unwrap();
            assert!(error.starts_with("ERROR: E_LIFECYCLE_FAILED: Native project"));
            assert!(error.contains(&format!("nothing was {verb}.")));
            assert_eq!(error.contains("pending"), status == "pending");
            assert!(!error.contains("private-argument"));
        }
        let logs = json_output(
            command("logs", branch)
                .args(["--no-follow", "--json", "web"])
                .output()
                .unwrap(),
            1,
        );
        assert_eq!(logs["error"]["code"], "E_LIFECYCLE_FAILED");
        assert!(!f.path.join("handoffs").exists());
        assert_eq!(fs::read(&path).unwrap(), intent);
    }
    for options in [&["--json"][..], &["--recover", "--json"]] {
        assert_eq!(
            command("down", "testing")
                .args(options)
                .status()
                .unwrap()
                .code(),
            Some(74)
        );
    }
    assert_eq!(fs::read(&path).unwrap(), intent);
    fs::write(&path, b"invalid").unwrap();
    let result = command("ps", "testing")
        .args(["--timings-file", "trace"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(74));
    assert!(result.stdout.is_empty() && result.stderr.is_empty());
    assert!(!f.path.join("trace").exists());
    assert_eq!(
        fs::read_to_string(f.path.join("handoffs")).unwrap(),
        "full\nfull\nfull\n"
    );
    assert!(!f.path.join("invoked").exists());
}

// A matching Compose-era autostart marker must remain untouched until the
// handler that owns this pool recovery accepts the request.
#[test]
fn a_named_recovery_selects_one_handler_before_changing_autostart() {
    let f = Fixture::new();
    let root = f.path.join("project");
    project(&root);
    let home = f.path.join("native");
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    f.script("hack-native", "touch invoked; exit 88");
    f.script("hack-cli-compat", "echo full >> handoffs; exit 74");
    let registry = f.path.join(".hack/projects.json");
    let start = pending(&root, &home, "topic");
    let text = fs::read_to_string(&start).unwrap();
    let scope = text
        .strip_prefix(r#"{"scope":"#)
        .unwrap()
        .split_once(r#","record":"#)
        .unwrap()
        .0;
    let journal = start
        .with_extension("")
        .with_extension("json.recovery.json");
    let mut history = json!({"scope":scope,"record":{
        "version":3,"kind":"native-authored-project-recovery","phase":"prepared",
        "lease_releasing":false,"mutation_releasing":false,"next_lease":null,"next_mutation":null
    }});
    let request = |args: &[&str], transfer: bool, count: usize| {
        let marker = json!({"paused":args[0]=="up","branch":"topic","lastResult":null,"lastAttemptBootId":null});
        let store = json!({"version":1,"projects":[{
            "id":"r","name":"example","repoRoot":root,"projectDir":root.join(".hack"),
            "projectDirName":".hack","createdAt":"then","autostart":marker
        }]});
        let bytes = serde_json::to_vec(&store).unwrap();
        fs::write(&registry, &bytes).unwrap();
        let result = f
            .cmd()
            .env("HACK_RUNTIME_BACKEND", "native")
            .env("HACK_NATIVE_HOME", &home)
            .args(args)
            .args(["--branch", "topic", "--path"])
            .arg(&root)
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(if transfer { 74 } else { 1 }),
            "{args:?} {result:?}"
        );
        assert_eq!(fs::read(&registry).unwrap(), bytes);
        assert_eq!(
            fs::read_to_string(f.path.join("handoffs")).unwrap(),
            "full\n".repeat(count)
        );
        assert!(!f.path.join("invoked").exists());
    };
    request(&["down", "--recover"], true, 1);
    fs::write(&journal, serde_json::to_vec(&history).unwrap()).unwrap();
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o600)).unwrap();
    request(&["ps"], true, 2);
    request(&["down", "--recover"], true, 3);
    request(&["up", "-d"], false, 3);
    request(&["restart"], false, 3);
    fs::remove_file(&start).unwrap();
    history["record"]["phase"] = json!("complete");
    history["record"]["lease_releasing"] = json!(true);
    history["record"]["mutation_releasing"] = json!(true);
    fs::write(&journal, serde_json::to_vec(&history).unwrap()).unwrap();
    request(&["up", "-d"], true, 4);
    request(&["restart"], true, 5);
    assert_eq!(
        fs::read(&journal).unwrap(),
        serde_json::to_vec(&history).unwrap()
    );
}
