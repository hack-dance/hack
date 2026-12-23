//! Exercise real configuration resolution with a private HOME in each
//! subprocess. No process-wide environment changes or live runtime needed.
use super::*;
use std::{env, process::Command};

const CHILD: &str = "HACK_TEST_AUTHORED_ADDRESS_CASE";
const TEST: &str =
    "authored::tests::routes::routed_status_binds_the_selected_host_and_machine_port";

#[test]
fn routed_status_binds_the_selected_host_and_machine_port() {
    if let Ok(mode) = env::var(CHILD) {
        return exercise(&mode);
    }
    for mode in [
        "start",
        "status",
        "status-change",
        "status-human",
        "absent",
        "wide",
        "host-change",
        "foreign",
        "replaced",
        "stopped",
        "single",
        "setup",
        "machine",
        "explicit",
        "invalid",
        "missing-name",
        "denied",
        "branch",
        "changed",
        "alias-edited",
        "unrouted",
        "custom-compiler",
    ] {
        let home = Store::new();
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args(["--exact", TEST, "--test-threads=1", "--nocapture"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &home.home)
            .env("TMPDIR", &home.root)
            .env("HACK_RUNTIME_BACKEND", "native")
            .env(CHILD, mode)
            .current_dir(&home.home);
        if matches!(mode, "explicit" | "denied" | "missing-name") {
            cmd.env("HACK_NATIVE_CADDY_BINARY", "/unused")
                .env("HACK_NATIVE_CADDY_SHA256", "a".repeat(64))
                .env("HACK_NATIVE_HTTPS_PORT", "443");
        } else if mode == "invalid" {
            cmd.env("HACK_NATIVE_HTTPS_PORT", "8855");
        } else if mode == "custom-compiler" {
            cmd.env("HACK_CONFIG_COMPILER_BINARY", "/unused");
        }
        let response = cmd.output().unwrap();
        assert!(response.status.success(), "{mode}: {response:?}");
        let stdout = String::from_utf8(response.stdout).unwrap();
        assert!(stdout.contains("1 passed"), "{mode}: {stdout}");
        check_answer(mode, &stdout);
    }
}

fn check_answer(mode: &str, output: &str) {
    if mode == "start" {
        return;
    }
    if matches!(mode, "denied" | "custom-compiler") {
        assert!(!output.contains('{'));
        return;
    }
    if mode == "status-human" {
        assert!(output.contains("Native (preview)") && output.contains("HACK_RUNTIME_BACKEND"));
        assert!(output.contains("NATIVE SERVICE") && output.contains("HEALTH"));
        assert!(output.contains("https://fixture.hack.test:9443") && output.contains("healthy"));
        return;
    }
    if mode == "wide" {
        assert!(output.contains("CONTAINER") && output.contains("EXIT CODE"));
        assert!(output.contains("https://fixture.hack.test:9443") && output.contains("healthy"));
        assert!(!output.contains("8080"));
        return;
    }
    let response: Value =
        serde_json::from_str(&output[output.find('{').unwrap()..=output.rfind('}').unwrap()])
            .unwrap();
    if matches!(mode, "foreign" | "replaced" | "status-change") {
        assert_eq!(response["error"]["code"], "E_LIFECYCLE_FAILED");
        assert!(response.get("data").is_none());
        assert!(!output.contains("https://"));
        return;
    }
    if mode == "stopped" {
        assert_eq!(response["data"]["status"], "runtime_not_running");
        assert_eq!(response["data"]["items"], json!([]));
        return;
    }
    if mode == "status" {
        let data = &response["data"];
        assert_eq!(data["engine_source"], "environment");
        assert_eq!(data["engine"], "native");
        assert!(data.get("provider").is_some_and(Value::is_null));
        assert_eq!(data["autostart"]["enabled"], false);
        assert_eq!(data["autostart_global"]["paused"], false);
        let routes = data["routes"].as_array().unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0]["url"], "https://fixture.hack.test:9443");
        assert_eq!(routes[0]["service"], "web");
        assert_eq!(routes[0]["serving"], true);
    } else {
        assert!(
            response["data"].get("engine").is_none() && response["data"].get("routes").is_none()
        );
    }
    let item = &response["data"]["items"][0];
    assert_eq!(item["state"], "running");
    let expected = match mode {
        "explicit" => Some("https://fixture.hack.test"),
        "missing-name" => Some("https://fixture.hack.local"),
        "setup" => Some("https://fixture.hack.test:18443"),
        "machine" | "status" => Some("https://fixture.hack.test:9443"),
        "branch" => Some("https://feature.fixture.hack.test:9443"),
        "alias-edited" | "single" => Some("https://fixture.hack.local:9443"),
        _ => None,
    };
    assert_eq!(
        item.get("address"),
        expected.map(Value::from).as_ref(),
        "{mode}"
    );
}

fn exercise(mode: &str) {
    if mode == "start" {
        return routed_start(Path::new(&env::var_os("HOME").unwrap()));
    }
    let branch = (mode == "branch").then_some("feature");
    let mut f = Store::for_branch(branch);
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    let mut doc = json!({
        "schema_version":1,"name":"fixture",
        "services":{"web":{"image":"example/web:1"}},
        "routes":{"http":{"web":{"hostname":"project","service":"web","port":8080}}},
        "oauth":{"enabled":true,"tld":"test"}
    });
    if mode == "alias-edited" {
        doc["oauth"]["tld"] = json!("new");
    }
    if mode != "missing-name" {
        fs::write(f.dir.join("hack.project.json"), doc.to_string()).unwrap();
    }
    let prefix = if mode == "branch" { "feature." } else { "" };
    let first = format!("{prefix}fixture.hack.local");
    let alias = format!("{prefix}fixture.hack.test");
    if mode != "unrouted" {
        let hosts = if mode == "single" {
            vec![first]
        } else {
            vec![first, alias]
        };
        f.wire["record"]["receipt"]["resources"]["container:web"]["routing"] =
            json!({"hostnames":hosts,"port":8080});
    }
    f.save();
    let path = f.project.root.to_str().unwrap();
    let cmd = if mode.starts_with("status") {
        // Each scenario runs in its own process with an isolated home.
        env::set_current_dir(&f.project.root).unwrap();
        let cmd = if mode == "status-human" {
            parse(&["status"])
        } else {
            parse(&["status", "--json"])
        };
        assert_eq!(Request::parse(&cmd, false), Some(Request::Status));
        cmd
    } else if let Some(branch) = branch {
        parse(&["ps", "--path", path, "--json", "--branch", branch])
    } else {
        parse(&[
            "ps",
            "--path",
            path,
            if mode == "wide" { "--wide" } else { "--json" },
        ])
    };
    let pins: Value =
        serde_json::from_str(include_str!("../../../../runtime-core/provider-pins.json")).unwrap();
    let provider = f.home.join(".hack-local/providers");
    if mode != "absent" {
        fs::create_dir_all(&provider).unwrap();
        write(
            &provider.join(format!(
                "caddy-{}",
                pins["caddy"]["version"].as_str().unwrap()
            )),
            b"never execute",
        );
    }
    let dir = home.join(".config/hack/native/fixture");
    let file = dir.join("settings.json");
    if !matches!(mode, "absent" | "setup") {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();
        let grant = if matches!(mode, "denied" | "unrouted") {
            &home
        } else {
            &f.project.root
        };
        let settings = json!({"version":1,"projectRoots":[grant],
            "https":{"caddyBinary":"/unused","caddySha256":"c".repeat(64),"port":9443}});
        write(&file, settings.to_string().as_bytes());
    }
    let mut candidate = Candidate::discover_installed(&f.home).unwrap();
    candidate.executable = f.home.join("runtime");
    write(&candidate.executable, b"never execute");
    let saved = Selection::read(&f.project, &f.home, branch, &candidate).unwrap();
    let mut observed = f.reply(json!({"outcome":"observed","snapshot":{
        "receipt":saved.receipt.as_ref().unwrap(),
        "observations":{"web":{"state":"running","health":"healthy"}}
    }}));
    let session = Session {
        binary: RuntimeFile::open(&candidate.executable).unwrap(),
        project: Project::select(&cmd).unwrap(),
        saved,
        candidate,
    };
    let requested = f.root.join("requested");
    let marker = requested.clone();
    let record = f.record.clone();
    let doc = f.dir.join("hack.project.json");
    let case = mode.to_owned();
    let result = observe::live(
        &cmd,
        Request::Status,
        session,
        timings::Finite::prepare(&cmd, &f.home).unwrap(),
        move |request, _, run| {
            // create_new fails on a second request.
            assert!(!marker.exists());
            write(&marker, b"read");
            assert_eq!(request, &Request::Status);
            assert_eq!(run, "a".repeat(32));
            match case.as_str() {
                "changed" => fs::remove_file(file).unwrap(),
                "host-change" | "status-change" => {
                    fs::write(doc, br#"{"name":"fixture"}"#).unwrap()
                }
                "replaced" => fs::rename(record, marker.with_extension("new")).unwrap(),
                "stopped" => return Err(CandidateError::new("runtime_not_running", "stopped")),
                "foreign" => {
                    observed["result"]["snapshot"]["receipt"]["resources"]["container:web"]["routing"] =
                        json!({"hostnames":["other.test"],"port":8080})
                }
                _ => {}
            }
            Ok(observed)
        },
    );
    if matches!(mode, "denied" | "custom-compiler") {
        assert!(result.is_none() && !requested.exists());
    } else {
        assert!(requested.exists());
        let failed = matches!(mode, "foreign" | "replaced" | "status-change");
        assert_eq!(
            result.unwrap().unwrap(),
            if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        );
    }
}

/// Run in the same isolated HOME used for machine routing inspection.
fn routed_start(home: &Path) {
    use hack_runtime_core::provider::graph::native::selection;
    use std::os::unix::fs::PermissionsExt;
    let branch = Some("topic");
    let mut f = Store::for_branch(branch);
    f.runtime.executable = f.home.join("runtime");
    let binary = f.home.join("caddy");
    let bytes = b"test executable, never run";
    let install = |p: &Path| {
        write(p, bytes);
        fs::set_permissions(p, fs::Permissions::from_mode(0o700)).unwrap();
    };
    install(&binary);
    install(&f.runtime.executable);
    let dir = home.join(".config/hack/native/fixture");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .unwrap();
    let settings = json!({"version":1,"projectRoots":[f.project.root],
        "https":{"caddyBinary":binary,"caddySha256":format!("{:x}", Hex(Sha256::digest(bytes))),"port":9443}});
    write(&dir.join("settings.json"), settings.to_string().as_bytes());
    mkdir(&f.dir.join(".internal"));
    super::delivery::prepare(&f, branch);
    let file = f.dir.join("hack.project.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for svc in ["web", "other"] {
        doc["services"][svc]["image"] = json!(format!("sha256:{}", "2".repeat(64)));
    }
    doc["routes"] = json!({"http":{"web":{"hostname":"project","service":"web","port":8080}}});
    doc["oauth"] = json!({"enabled":true,"tld":"test"});
    fs::write(file, doc.to_string()).unwrap();
    let req = environment::Requested::parse(&parse(&[
        "up",
        "-d",
        "--branch",
        "topic",
        "--profile",
        "ui",
        "--env",
        "qa",
    ]))
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let signal = AtomicUsize::new(0);
    let prepare = || {
        req.start(&f.project, branch, &f.runtime, deadline, &signal)
            .map(Result::unwrap)
    };
    let draft = prepare().expect("a known HTTPS deployment must permit startup");
    assert!(draft.route_identity().is_some());
    assert_eq!(
        draft.address(),
        Some("https://topic.fixture.hack.test:9443")
    );
    let mut launch = draft.resolve(&f.runtime, &Default::default()).unwrap();
    let mut owner = crate::saved::Admission::begin(
        &f.project,
        &f.home,
        branch,
        &f.runtime,
        launch.run(),
        &signal,
    )
    .unwrap();
    let source = owner.source(launch.source(), &signal).unwrap();
    let doc: Value = serde_json::from_slice(&fs::read(&source).unwrap()).unwrap();
    assert_eq!(doc["publish_route"], true);
    let reread = selection::Source::read(&source)
        .unwrap()
        .select(&f.runtime, deadline)
        .unwrap();
    assert_eq!(reread.review(), launch.review());
    launch.check(&f.runtime, &signal).unwrap();
    fs::rename(&binary, binary.with_extension("old")).unwrap();
    install(&binary);
    assert!(launch.delivery(&f.runtime, &signal).is_none());
    fs::write(&binary, b"different").unwrap();
    assert!(prepare().is_none());
}
