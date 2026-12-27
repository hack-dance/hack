//! Installed Direct VM acceptance with the same files as the plan-level tests.
#[path = "examples/build.rs"]
mod build;
#[path = "../common/direct_examples.rs"]
mod fixture;
#[path = "../common/offline_setup.rs"]
mod offline_setup;
#[path = "examples/runtime_bench.rs"]
mod runtime_bench;

use super::*;
use std::path::Path;

fn services_for(name: &str) -> &'static [&'static str] {
    match name {
        "hack-runtime-bench" => &["api", "cache", "db", "web"],
        "web-postgres" => &["db", "deps", "web"],
        "perf-multiservice" => &["api", "cache", "db", "migrate", "web", "worker"],
        _ => panic!("unknown example"),
    }
}

// Check the guest itself after each boot and restart. Resolve the socket
// from the private test directory, never from an arbitrary saved path.
fn check_guest(state: &hack_vmm::stack_runner::StackState, dir: &Path) {
    use hack_vm_protocol::{CAP_DAEMON, DaemonKind, DaemonLifecycle, client::Session};
    use std::os::unix::fs::FileTypeExt;

    let socket = dir.join("agent.sock");
    assert!(socket == state.agent_sock && socket.canonicalize().unwrap() == socket);
    assert!(socket.symlink_metadata().unwrap().file_type().is_socket());
    let deadline = Duration::from_secs(2);
    let stream = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .unwrap()
        .block_on(async {
            tokio::time::timeout(deadline, tokio::net::UnixStream::connect(&socket))
                .await
                .expect("agent connection timed out")
                .unwrap()
                .into_std()
                .unwrap()
        });
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(deadline)).unwrap();
    stream.set_write_timeout(Some(deadline)).unwrap();
    let mut session = Session::ready(&stream, deadline).expect("guest agent unavailable");
    assert!(session.boot == state.boot_uuid && session.incarnation == state.incarnation_uuid);
    assert!(
        session.has_capability(CAP_DAEMON),
        "missing daemon observation"
    );
    for kind in [
        DaemonKind::Dockerd,
        DaemonKind::Containerd,
        DaemonKind::Buildkitd,
    ] {
        let daemon = session
            .daemon_status(kind)
            .expect("guest daemon observation failed");
        assert!(
            daemon.state == DaemonLifecycle::Stopped && daemon.pid == 0,
            "unexpected active guest daemon: {kind:?}"
        );
    }
}

// A Native report alone could also come from the compatibility pool.
// Check the private VMM state without printing state, identifiers or paths.
fn confirmed_boot(project: &Project, name: &str) -> String {
    let local = project.root.join("n/.hack-local");
    assert!(!local.join("pool").try_exists().unwrap());
    assert!(!project.root.join("home/action").try_exists().unwrap());
    let mut stacks = local
        .join("run/hack-vmm/stacks")
        .read_dir()
        .unwrap()
        .filter_map(|entry| {
            let path = entry.unwrap().path().join("stack-state.json");
            path.try_exists().unwrap().then(|| {
                let stack: hack_vmm::stack_runner::StackState =
                    serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                (stack, path)
            })
        });
    let (mut stack, path) = stacks.next().expect("missing Direct VM");
    assert!(stacks.next().is_none(), "multiple active VMs");
    assert!(!stack.provisional && !stack.boot_uuid.is_empty());
    check_guest(&stack, path.parent().unwrap());
    stack.services.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    assert!(
        stack
            .services
            .iter()
            .map(|s| s.id.as_str())
            .eq(services_for(name).iter().copied()),
        "unexpected Direct VM service list"
    );
    stack.boot_uuid
}

fn timed(project: &Project, name: &str, phase: &str, args: &[&str]) {
    let started = std::time::Instant::now();
    project.run(args);
    eprintln!(
        "{name} {phase} elapsed_ms={}",
        started.elapsed().as_millis()
    );
}

fn check_snapshot(project: &Project, reference: &Path, name: &str, running: bool) {
    let ps = project.compare_report(reference, &["ps", "--json"]);
    let args = ["status", "--project", name, "--json"];
    let status = project.compare_report(reference, &args);
    let routes = status["data"].get("routes");
    if running {
        assert!(routes.and_then(Value::as_array).is_some_and(|rows| {
            !rows.is_empty() && rows.iter().all(|row| row["serving"] == true)
        }));
        let runtime = |cli: &Path| {
            installed_assets(cli)
                .join("native/hack-native")
                .canonicalize()
        };
        if let (Ok(other), Ok(active)) = (runtime(reference), runtime(&project.hack))
            && other != active
        {
            let output = project.command_at(reference, &args).output().unwrap();
            assert!(output.status.success());
            let separate: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(separate["data"]["status"], "observed");
            assert!(separate["data"].get("routes").is_none());
        }
    } else {
        assert!(routes.is_none());
    }
    let listing = project.compare_report(
        reference,
        &[
            "projects",
            "--observe",
            "--runtime",
            "--no-daemon",
            "--project",
            name,
            "--json",
        ],
    );
    let expected = if running { "observed" } else { "not_started" };
    for report in [ps, status] {
        let data = &report["data"];
        assert_eq!(data["backend"], "native");
        assert_eq!(data["status"], expected);
        if running {
            let mut services: Vec<_> = data["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["service"].as_str().unwrap())
                .collect();
            services.sort_unstable();
            assert_eq!(services, services_for(name));
        }
    }
    let row = &listing["data"]["projects"][0];
    assert_eq!(row["state"], if running { "running" } else { "stopped" });
    if project.standard {
        assert_eq!(row["engine_source"], "default");
        assert_eq!(row["engine_reason"], "eligible");
    }
    assert!(!project.root.join("n/.hack-local/pool").exists());
    assert!(!project.root.join("home/action").exists());
}

// Start one JSON stream even when following all services. Allow time for
// the next poll before interrupting a live terminal.
fn check_follow(project: &Project, reference: &Path, name: &str) {
    for binary in [project.hack.as_path(), reference] {
        for single in [true, false] {
            let mut args = vec!["logs", "--json", "--follow", "--tail", "0"];
            if single {
                args.push("db");
            }
            let mut terminal =
                Pty::spawn_with_stderr(&mut project.command_at(binary, &args), Some(Stdio::null()));
            terminal.until_within(Duration::from_secs(15), "Direct JSON stream start", |p| {
                p.sent("hack.logs.v1")
            });
            std::thread::sleep(Duration::from_millis(750));
            terminal.send(&[3]);
            terminal.expect_exit(130);
            let mut events = Vec::new();
            for line in terminal.bytes.split(|&b| b == b'\n') {
                // The controlling terminal can echo Ctrl-C before the end record.
                let line = line.strip_prefix(b"^C").unwrap_or(line);
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                let event: Value = serde_json::from_slice(line).expect("invalid stream record");
                assert_eq!(event["backend"], "native");
                events.push(event);
            }
            let kinds = events
                .iter()
                .map(|e| e["type"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(kinds.first(), Some(&"start"));
            assert_eq!(
                kinds.last(),
                Some(&"end"),
                "{} single={single}",
                if binary == reference {
                    "reference"
                } else {
                    "rust"
                }
            );
            assert!(kinds[1..kinds.len() - 1].iter().all(|&s| s == "log"));
            let names: &[&str] = if single { &["db"] } else { services_for(name) };
            assert_eq!(events[0]["schema"], "hack.logs.v1");
            assert_eq!(events[0]["follow"], true);
            assert_eq!(events[0]["services"], serde_json::json!(names));
            assert_eq!(events.last().unwrap()["reason"], "exit:130");
        }
    }
}

fn check_storage(project: &Project, name: &str, insert: bool, local: bool) -> i64 {
    // Use the fixture's container environment, never credentials on the host.
    let setup = if insert {
        "CREATE TABLE cli_marker (id integer); INSERT INTO cli_marker VALUES (743);"
    } else {
        ""
    };
    let sql = format!(
        "{setup} SELECT id, (extract(epoch FROM pg_postmaster_start_time())*1000000)::bigint FROM cli_marker;"
    );
    let output = project.run(&[
        "exec",
        "db",
        "--",
        "/bin/sh",
        "-ec",
        r#"exec psql -XqAt -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$POSTGRES_DB" -c "$1""#,
        "probe",
        &sql,
    ]);
    let postmaster = output
        .strip_prefix(b"743|")
        .and_then(|s| s.strip_suffix(b"\n"))
        .expect("did not recover the original marker");
    let started = std::str::from_utf8(postmaster)
        .unwrap()
        .parse::<i64>()
        .unwrap();
    assert!(started > 0);
    let body = project.frontend.as_ref().unwrap().get(
        project,
        &format!("{name}.hack.local"),
        &["open", "--json"],
    );
    let result: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(result["ok"], true);
    if name == "web-postgres" {
        assert!(
            result["database"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
        );
    } else {
        assert!(result["api"].is_object());
        assert_eq!(result["api"]["redisOk"], true);
        if local {
            assert_eq!(result["generatedFiles"], 1500);
            // The API directory contains ten packages and the manifest.
            assert_eq!(result["api"]["builtModuleDirs"], 11);
        }
    }
    started
}

enum Case {
    Web,
    Granted,
    Prebuilt,
    Local,
    PullThenOffline,
}

// After a successful shutdown the saved run owns the project. A pull can
// inspect Dockerfile bases even if this edited graph cannot be started.
fn retained_pull(project: &Project, reference: &Path) {
    let root = project.root.join("project");
    let file = root.join(".hack/docker-compose.yml");
    let original = fs::read(&file).unwrap();
    let runs = root.join(".hack/.internal/native-runs");
    let snapshot = || {
        fs::read_dir(&runs)
            .unwrap()
            .map(|item| {
                let entry = item.unwrap();
                (entry.file_name(), fs::read(entry.path()).unwrap())
            })
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let initial = snapshot();
    assert!(
        initial
            .keys()
            .any(|name| Path::new(name).extension().is_some_and(|ext| ext == "json"))
    );

    // Leave the old web scope in the managed layer. The selected build
    // uses a sparse context one byte over the fresh launch budget. There
    // is no external base to download.
    let context = root.join("image");
    fs::create_dir(&context).unwrap();
    let dockerfile = b"FROM scratch\nCOPY large /tmp/large\n";
    fs::write(context.join("Dockerfile"), dockerfile).unwrap();
    fs::File::create_new(context.join("large"))
        .unwrap()
        .set_len(512 * 1024 * 1024 + 1 - dockerfile.len() as u64)
        .unwrap();
    let doc = "name: web-postgres\nservices:\n  tool:\n    build: ../image\n";
    for (input, forced, expected) in [
        (doc, false, None),
        ("services: []\n", true, Some("E_UNEXPECTED")),
        (
            "services: []\n",
            false,
            Some(if project.standard {
                "E_COMPOSE_FAILED"
            } else {
                "E_UNEXPECTED"
            }),
        ),
    ] {
        fs::write(&file, input).unwrap();
        let check = |bin: &Path| {
            let mut cmd = project.command_at(bin, &["pull", "--profile", "retired", "--json"]);
            if forced {
                cmd.env("HACK_RUNTIME_BACKEND", "native");
            }
            cmd.output().unwrap()
        };
        let observed = [check(&project.hack), check(reference)];
        fs::write(&file, &original).unwrap();
        for out in observed {
            assert_eq!(out.status.code(), Some(i32::from(expected.is_some())));
            assert!(out.stderr.is_empty());
            let report: Value = serde_json::from_slice(&out.stdout).unwrap();
            if let Some(code) = expected {
                assert_eq!(report["error"]["code"], code);
            } else {
                assert_eq!(report["ok"], true);
                assert!(
                    report["data"]["images"]
                        .as_array()
                        .is_some_and(Vec::is_empty)
                );
            }
        }
        assert!(snapshot() == initial);
        project.quiet();
    }
}

// A rejected restart must leave both the VM and its PostgreSQL process
// running. Check the database startup time too, since a successful in-place
// restart normally preserves the VM's boot identity.
fn check_boot_settings(project: &Project, name: &str, boot: &str, initial: i64) {
    for (key, value) in [
        ("HACK_NATIVE_VMM", "smolvm"),
        ("HACK_NATIVE_ADMISSION_REUSE_SECONDS", "601"),
        ("HACK_NATIVE_HOT_RELOAD", "never"),
        ("HACK_NATIVE_POST_START_RECLAIM", "0"),
        ("HACK_NATIVE_ALLOW_HOSTS", "bad.local"),
        ("HACK_NATIVE_PREPARED_BASE", "disabled"),
        ("HACK_NATIVE_PREPARED_BASE_STORE", "/bases"),
        ("HACK_NATIVE_HOT_RELOAD_SKIP", "../outside"),
    ] {
        let output = project
            .command(&["restart", "--json"])
            .env(key, value)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{key}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["error"]["code"], "E_CONFIG_INVALID", "{key}");
        assert!(report["error"]["message"].as_str().unwrap().contains(key));
        assert!(boot == confirmed_boot(project, name));
        assert_eq!(initial, check_storage(project, name, false, false));
    }
    let result = project
        .command(&["restart", "--json"])
        .env("HACK_NATIVE_VMM", "hack-vmm")
        .env("HACK_NATIVE_ADMISSION_REUSE_SECONDS", "0")
        .env("HACK_NATIVE_HOT_RELOAD", "auto")
        .env("HACK_NATIVE_POST_START_RECLAIM", "1")
        .env("HACK_NATIVE_PREPARED_BASE", "off")
        .output()
        .unwrap();
    assert!(result.status.success(), "explicit default restart failed");
}

// Keep the parent and .hack private. The unprivileged guest reads these
// copies even when the caller's umask or the source checkout is restrictive.
const WEB_SOURCES: &[&str] = &["bun.lock", "package.json", "src", "src/server.ts"];
const MULTI_SOURCES: &[&str] = &[
    "api",
    "api/src",
    "api/src/server.ts",
    "migrate",
    "migrate/migrate.ts",
    "web",
    "web/server.ts",
    "worker",
    "worker/worker.ts",
];

fn guest_access(root: &Path, sources: &[&str], private: bool) {
    assert!(root.symlink_metadata().unwrap().is_dir());
    fs::set_permissions(root, fs::Permissions::from_mode(0o755)).unwrap();
    for name in sources {
        let path = root.join(name);
        let metadata = path.symlink_metadata().unwrap();
        assert!(metadata.is_dir() || metadata.is_file());
        let shared = if metadata.is_dir() { 0o755 } else { 0o644 };
        let mode = if private { shared & 0o700 } else { shared };
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
}

fn cycle(case: Case) {
    let (source, name) = match case {
        Case::Web | Case::Granted => (fixture::WEB, "web-postgres"),
        Case::Prebuilt | Case::Local | Case::PullThenOffline => {
            (fixture::MULTI, "perf-multiservice")
        }
    };
    let local = matches!(case, Case::Local | Case::PullThenOffline);
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let mut project = Project::configured(name, |root| {
        let web = matches!(case, Case::Web | Case::Granted);
        fixture::copy(source, root, !web);
        guest_access(root, if web { WEB_SOURCES } else { MULTI_SOURCES }, false);
        match case {
            Case::Web | Case::Granted => {}
            Case::Prebuilt => fixture::use_prebuilt_api(root),
            Case::Local | Case::PullThenOffline => build::generate(root),
        }
    });
    assert!(!project.root.join("n").exists());
    if matches!(case, Case::Granted) {
        assert!(project.standard, "exercise automatic engine selection");
        project.use_saved_grant = true;
        // A fresh standard installation must handle the explicit defaults in
        // legacy templates without launching the compatibility executable.
        let config_path = project.root.join("project/.hack/hack.config.json");
        let mut config: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
        config["ownership"] = serde_json::json!({"mode":"local"});
        config["localDirectories"] = serde_json::json!([]);
        config["internal"] = serde_json::json!({"dns":false,"tls":false});
        config["oauth"] = serde_json::json!({"enabled":false,"tld":"gy"});
        fs::write(config_path, serde_json::to_vec(&config).unwrap()).unwrap();
        let settings = project.root.join("project/.hack/hack.env.default.yaml");
        let saved = fs::read_to_string(&settings).unwrap();
        fs::write(
            settings,
            format!(
                "{}\n    ACTIVE_SCOPE: current\n  retired:\n    ACTIVE_SCOPE: retired\n    RETIRED_ONLY: old\n",
                saved.trim_end()
            ),
        ).unwrap();
        let denied = project.command(&["up", "-d", "--json"]).output().unwrap();
        assert_eq!(denied.status.code(), Some(1));
        let report: Value = serde_json::from_slice(&denied.stdout).unwrap();
        assert_eq!(report["error"]["code"], "E_PERMISSION");
        assert!(!project.root.join("n").exists());
        offline_setup::accept_share(&mut project.command(&["native", "setup"]));
        project.quiet();
    }
    project.frontend = Some(authored::Frontend::selected().expect("verified Caddy"));
    let reference = project.reference().expect("TypeScript CLI path");
    if local {
        build::prepare(&project);
    }

    if matches!(case, Case::PullThenOffline) {
        let result = project.run(&["pull", "--json"]);
        assert_pull_receipts(
            &project,
            &result,
            &[
                "docker.io/library/postgres:17.6-alpine",
                "docker.io/library/redis:8.2-alpine",
                "docker.io/oven/bun:1.4.4-slim",
            ],
        );
        project.check_pull_only();
        timed(
            &project,
            name,
            "first-offline",
            &["up", "-d", "--offline", "--json"],
        );
    } else {
        timed(&project, name, "fresh", &["up", "-d", "--json"]);
    }
    let boot = confirmed_boot(&project, name);
    check_snapshot(&project, &reference, name, true);
    if matches!(case, Case::Granted) {
        let args = [
            "exec",
            "web",
            "--",
            "/bin/sh",
            "-ec",
            r#"test "$ACTIVE_SCOPE" = current && test -z "${RETIRED_ONLY+x}""#,
        ];
        for bin in [&project.hack, &reference] {
            let output = project.command_at(bin, &args).output().unwrap();
            assert!(output.status.success(), "unexpected managed service scope");
            assert!(output.stdout.is_empty());
        }
    }
    let initial = check_storage(&project, name, true, local);
    let receipt = local.then(|| build::Receipt::read(&project));
    check_follow(&project, &reference, name);

    if let Some(cached) = &receipt {
        cached.refuse_live_change(&project, name, &boot);
    }
    if matches!(case, Case::Granted) {
        check_boot_settings(&project, name, &boot, initial);
    } else {
        timed(&project, name, "restart", &["restart", "--json"]);
    }
    assert!(
        boot == confirmed_boot(&project, name),
        "restart replaced the VM"
    );
    let restarted = check_storage(&project, name, false, local);
    if let Some(cached) = &receipt {
        cached.unchanged(&project);
    }
    assert!(
        initial != restarted,
        "restart left the old PostgreSQL process running"
    );
    timed(&project, name, "down", &["down", "--json"]);
    project.quiet();
    check_snapshot(&project, &reference, name, false);

    timed(
        &project,
        name,
        "offline",
        &["up", "-d", "--offline", "--json"],
    );
    assert!(
        boot != confirmed_boot(&project, name),
        "offline start reused the stopped VM"
    );
    let reopened = check_storage(&project, name, false, local);
    if let Some(cached) = &receipt {
        cached.unchanged(&project);
    }
    assert!(
        restarted != reopened,
        "offline start reused the previous PostgreSQL process"
    );
    timed(&project, name, "offline-down", &["down", "--json"]);
    project.quiet();
    if matches!(case, Case::Web) {
        retained_pull(&project, &reference);
    }
    assert!(!project.root.join("home/action").exists());
}

fn verify_mixed_status(project: &Project, url: &str, wrong_port: u16) {
    // Use a separate global Compose registry while leaving the VM's home
    // and the project's explicit Native selection unchanged between reads.
    let home = project.root.join("mixed-status");
    if !home.exists() {
        fs::create_dir(&home).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
        project.register(&home.join("projects.json"), "original", "web-postgres");
        fs::write(
            home.join("hack.config.json"),
            br#"{"runtime":{"engine":"compose"}}"#,
        )
        .unwrap();
    }
    let path = project.root.join("project/.hack/hack.config.json");
    let original = fs::read(&path).unwrap();
    let mut config: Value = serde_json::from_slice(&original).unwrap();
    config["runtime"] = serde_json::json!({"engine":"native"});
    fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    let replies = [true, false, true].map(|matched| {
        let mut command = project.command(&["status", "--json"]);
        command
            .current_dir(&project.root)
            .env_remove("HACK_RUNTIME_BACKEND")
            .env("HACK_HOME", &home)
            .env("HACK_DAEMON_AUTOSTART_DISABLE", "1");
        if !matched {
            command.env("HACK_NATIVE_HTTPS_PORT", wrong_port.to_string());
        }
        (matched, command.output())
    });
    fs::write(path, original).unwrap();
    for (matched, reply) in replies {
        let reply = reply.unwrap();
        assert_eq!(reply.status.code(), Some(0));
        let info: Value = serde_json::from_slice(&reply.stdout).unwrap();
        assert_eq!(info["engine"], "compose");
        let [row] = info["projects"].as_array().unwrap().as_slice() else {
            panic!("expected one registered checkout")
        };
        assert_eq!(row["engine"], "native");
        assert_eq!(row["backend"], "native");
        assert_eq!(row["status"], "running");
        let routes = row["routes"].as_array().unwrap();
        if matched {
            assert_eq!(routes.len(), 1);
            assert_eq!(routes[0]["url"], url);
            assert_eq!(routes[0]["serving"], true);
        } else {
            assert!(routes.is_empty());
        }
    }
}

fn verify_listener(project: &Project) {
    let open = ["open", "--json"];
    let healthy: Value = serde_json::from_slice(&project.run(&open)).unwrap();
    assert_eq!(healthy["serving"], true);
    let url = healthy["url"].as_str().unwrap();
    let mut other = url::Url::parse(url).unwrap();
    let port = other.port().unwrap() ^ 1;
    other.set_port(Some(port)).unwrap();
    let wrong = other.as_str().trim_end_matches('/');
    let mismatched = |args: &[&str]| {
        project
            .command(args)
            .env("HACK_NATIVE_HTTPS_PORT", port.to_string())
            .output()
            .unwrap()
    };
    let reply = mismatched(&open);
    assert!(reply.status.success());
    let reported: Value = serde_json::from_slice(&reply.stdout).unwrap();
    assert_eq!(reported["url"], wrong);
    assert_eq!(reported["serving"], false);
    assert!(reported.get("loopback_url").is_none());
    for args in [&["ps"][..], &["status", "--json"]] {
        let actual = project.run(args);
        assert!(String::from_utf8_lossy(&actual).contains(url));
        let reply = mismatched(args);
        assert!(reply.status.success());
        assert!(!String::from_utf8_lossy(&reply.stdout).contains(wrong));
    }
    verify_mixed_status(project, url, port);
    for args in [&["up", "-d", "--json"][..], &["restart", "--json"]] {
        assert_eq!(mismatched(args).status.code(), Some(1));
        let drift = project
            .command(args)
            .args(["--profile", "tools"])
            .output()
            .unwrap();
        assert_eq!(drift.status.code(), Some(1));
        for stream in [&drift.stdout, &drift.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains("--remove-data"));
        }
    }
}

#[test]
#[ignore = "requires installed Apple Silicon Rust and TypeScript CLIs and pinned Caddy"]
fn installed_routed_owner_handoff() {
    // The reference can observe authored Direct projects, but its Direct
    // startup path takes Compose input. Exercise both owners on that path.
    let name = "web-postgres";
    let mut project = Project::configured(name, |root| fixture::copy(fixture::WEB, root, false));
    guest_access(&project.root.join("project"), WEB_SOURCES, false);
    project.frontend = Some(authored::Frontend::selected().expect("verified Caddy"));
    let reference = project.reference().expect("TypeScript CLI path");
    // A binary override outside the selected bundle disables automatic selection.
    let assets = installed_assets(&project.hack);
    assert!(assets.join("native/hack-native").is_file());
    let peer = |args: &[&str]| {
        let output = project
            .command_at(&reference, args)
            .env("HACK_ASSETS_DIR", &assets)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "reference {} failed with {}",
            args[0],
            output.status
        );
    };
    let up = ["up", "-d", "--json"];
    let restart = ["restart", "--json"];
    let down = ["down", "--json"];
    peer(&up);
    let boot = confirmed_boot(&project, name);
    let first = check_storage(&project, name, true, false);
    verify_listener(&project);
    project.run(&up);
    assert_eq!(first, check_storage(&project, name, false, false));
    project.run(&restart);
    let second = check_storage(&project, name, false, false);
    assert_ne!(first, second);
    assert!(boot == confirmed_boot(&project, name));
    project.run(&down);
    project.quiet();

    project.run(&["up", "-d", "--offline", "--json"]);
    let reopened = confirmed_boot(&project, name);
    assert!(reopened != boot);
    let third = check_storage(&project, name, false, false);
    assert_ne!(second, third);
    verify_listener(&project);
    peer(&up);
    assert_eq!(third, check_storage(&project, name, false, false));
    peer(&restart);
    assert_ne!(third, check_storage(&project, name, false, false));
    assert!(reopened == confirmed_boot(&project, name));
    peer(&down);
    project.quiet();
    assert!(!project.root.join("home/action").exists());
}

#[cfg(direct_authored_builds)]
#[test]
#[ignore = "requires installed Apple Silicon CLI and HACK_TEST_DIRECT_BUILDKIT"]
fn installed_authored_local_build() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let project = Project::configured("lab", |root| {
        fs::create_dir(root.join("api")).unwrap();
        fs::write(
            root.join("api/Localfile"),
            "FROM busybox:1.37 AS app\nCOPY stamp /stamp\nENV IMAGE_MARK=from-image\nWORKDIR /tmp\nCMD [\"sleep\",\"3600\"]\n",
        )
        .unwrap();
        fs::write(root.join("api/stamp"), "original").unwrap();
        let doc = serde_json::json!({
            "schema_version":1,"name":"lab","profiles":["ui","inactive"],
            "environment":{"default_overlay":"qa"},
            "native":{"startTimeoutSeconds":180},
            "storage":{"work":{"kind":"persistent","scope":"worktree"}},
            "services":{
                "web":{"profiles":["ui"],"build":{"context":"api","dockerfile":"Localfile","target":"app"},
                    "mounts":[{"storage":"work","target":"/data","access":"read-write"}],
                    "readiness":{"kind":"exec","command":{"exec":["/bin/sh","-ec","test -s /stamp"]},"interval":"1s","timeout":"1s","retries":12},
                    "environment":{"SOURCE":{"unset":true},"DEST":{"env_ref":"SOURCE"}}},
                "unused":{"profiles":["inactive"],"build":{"context":"absent"}}
            }
        });
        fs::write(root.join(".hack/hack.project.json"), doc.to_string()).unwrap();
        fs::write(
            root.join(".hack/hack.env.qa.yaml"),
            "version: 1\nsecretsprovider: project_key\nvalues:\n  web: {SOURCE: alpha}\n",
        )
        .unwrap();
    });
    build::prepare(&project);
    let pull = project.run(&["pull", "--profile", "ui", "--json"]);
    assert_pull_receipts(&project, &pull, &["docker.io/library/busybox:1.37"]);
    project.check_pull_only();
    let start = ["up", "-d", "--profile", "ui", "--offline", "--json"];
    let verify = |script: &str| {
        project.run(&["exec", "web", "--", "/bin/sh", "-ec", script]);
    };
    timed(&project, "authored", "first-offline", &start);
    let receipt = build::Receipt::read(&project);
    verify(
        r#"test "$PWD" = /tmp && test "$IMAGE_MARK" = from-image && test -z "${SOURCE+x}" && test "$DEST" = alpha && test "$(cat /stamp)" = original && touch /data/keep"#,
    );
    timed(&project, "authored", "warm", &start);
    timed(&project, "authored", "restart", &["restart", "--json"]);
    receipt.unchanged(&project);
    let stamp = project.root.join("project/api/stamp");
    fs::write(stamp, "changed").unwrap();
    let denied = project.command(&["restart", "--json"]).output().unwrap();
    assert_eq!(denied.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&denied.stdout).unwrap();
    assert!(report["error"]["code"].is_string());
    receipt.unchanged(&project);
    verify(r#"test "$(cat /stamp)" = original && test -e /data/keep"#);
    project.run(&["down", "--json"]);
    project.quiet();
    timed(&project, "authored", "rebuilt-offline", &start);
    verify(r#"test "$(cat /stamp)" = changed && test -e /data/keep && test "$DEST" = alpha"#);
    project.run(&["down", "--json"]);
    project.quiet();
    assert!(!project.root.join("home/action").exists());
    assert!(
        !project
            .root
            .join("project/.hack/docker-compose.yml")
            .exists()
    );
}

#[test]
#[ignore = "requires an isolated Apple Silicon installation, a reference CLI and pinned Caddy"]
fn installed_web_postgres() {
    cycle(Case::Web);
}

#[test]
#[ignore = "requires installed standard Apple Silicon CLI, reference, Caddy and HACK_TEST_NATIVE_INPUTS"]
fn installed_setup_then_web_postgres() {
    cycle(Case::Granted);
}

#[test]
#[ignore = "requires an isolated Apple Silicon installation, a reference CLI and pinned Caddy"]
fn installed_six_prebuilt_services() {
    cycle(Case::Prebuilt);
}

#[test]
#[ignore = "requires the installed Apple Silicon CLI, reference, Caddy and HACK_TEST_DIRECT_BUILDKIT"]
fn installed_six_services_with_the_original_dockerfile() {
    cycle(Case::Local);
}

#[test]
#[ignore = "requires the installed Apple Silicon CLI, reference, Caddy and HACK_TEST_DIRECT_BUILDKIT"]
fn installed_pull_then_first_offline_build() {
    cycle(Case::PullThenOffline);
}

pub(super) fn assert_pull_receipts(project: &Project, output: &[u8], expected: &[&str]) {
    // Ask a fresh runtime process what it can resolve without a guest.
    // A successful archive receipt alone doesn't guarantee an offline start.
    let binary = installed_assets(&project.hack).join("native/hack-native");
    let status = project
        .command_at(&binary, &["--candidate-root"])
        .arg(project.root.join("n"))
        .args(["runtime", "image-tag-status", "--json"])
        .args(expected)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "tag status failed with {}",
        status.status
    );
    let records: Vec<Value> = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(
        records.len(),
        expected.len(),
        "missing durable tag resolutions"
    );
    let report: Value = serde_json::from_slice(output).unwrap();
    assert_eq!(report["ok"], true);
    let images = report["data"]["images"].as_array().unwrap();
    assert_eq!(images.len(), expected.len());
    for (image, expected) in images.iter().zip(expected.iter().copied()) {
        assert_eq!(image["platform"], "linux/arm64");
        assert_eq!(image["phase"], "archive-verified");
        assert_eq!(image["tag_resolution"]["source"], "registry");
        assert_eq!(image["tag_resolution"]["reference"], expected);
        let record = records
            .iter()
            .find(|record| record["reference"] == expected)
            .expect("missing tag record");
        assert_eq!(
            record["source_digest"],
            image["tag_resolution"]["source_digest"]
        );
        assert!(
            record["selections"]
                .as_array()
                .unwrap()
                .iter()
                .any(|selection| {
                    selection["platform"] == image["platform"]
                        && selection["image_id"] == image["image_id"]
                }),
            "no recorded selection for {expected}"
        );
        assert!(
            image["pinned_reference"]
                .as_str()
                .unwrap()
                .contains("@sha256:")
        );
    }
}

fn pull_build_bases(reference: bool) {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let project = Project::configured("pull-bases", |root| {
        fs::write(
            root.join(".hack/hack.config.json"),
            r#"{"name":"pull-bases","dev_host":"pull-bases.hack.local"}"#,
        )
        .unwrap();
        fs::write(
            root.join(".hack/docker-compose.yml"),
            r#"name: pull-bases
services:
  web:
    build: {context: ../web, target: ready}
  cache:
    image: redis:8.2-alpine
  other:
    image: postgres:17.6-alpine
    profiles: [maintenance]
"#,
        )
        .unwrap();
        fs::create_dir(root.join("web")).unwrap();
        fs::write(
            root.join("web/Dockerfile"),
            b"FROM postgres:17.6-alpine AS unused\nFROM oven/bun:1.4.4-slim AS ready\n",
        )
        .unwrap();
    });
    build::prepare(&project);
    let binary = if reference {
        project.reference().expect("installed TypeScript reference")
    } else {
        project.hack.clone()
    };
    let alias = project.root.join("parent");
    std::os::unix::fs::symlink(&project.root, &alias).unwrap();
    for through_alias in [false, true] {
        let mut command = project.command_at(&binary, &["pull", "--json"]);
        if through_alias {
            command
                .current_dir(&project.root)
                .arg("--path")
                .arg(alias.join("project"))
                .env("HACK_NATIVE_HOME", alias.join("n"));
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "pull failed with {} (parent alias: {through_alias})",
            output.status
        );
        assert_pull_receipts(
            &project,
            &output.stdout,
            &[
                "docker.io/library/redis:8.2-alpine",
                "docker.io/oven/bun:1.4.4-slim",
            ],
        );
        project.check_pull_only();
    }
    // A final link is not a parent alias. Never retry it through the
    // companion or start another engine, even with a trailing separator.
    if !reference {
        for (path, target) in [("checkout-link", "project"), ("home-link", "n")] {
            let link = project.root.join(path);
            std::os::unix::fs::symlink(project.root.join(target), &link).unwrap();
            for suffix in ["", "/", "/."] {
                let leaf = format!("{}{suffix}", link.display());
                let run = |bin: &Path| {
                    let mut child = project.command_at(bin, &["pull", "--json"]);
                    if target == "project" {
                        child.current_dir(&project.root).arg("--path").arg(&leaf);
                    } else {
                        child.env("HACK_NATIVE_HOME", &leaf);
                    }
                    let output = child.output().unwrap();
                    assert_eq!(output.status.code(), Some(1), "{path}{suffix}");
                    assert!(output.stderr.is_empty());
                    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                    assert_eq!(report["ok"], false);
                    project.check_pull_only();
                    report
                };
                let denied = run(&binary);
                if let Some(peer) = project.reference() {
                    assert!(denied == run(&peer), "refusal mismatch for {path}{suffix}");
                }
            }
        }
    }
}

impl Project {
    pub(super) fn check_pull_only(&self) {
        self.quiet();
        for family in ["native-runs", "native-authored-runs"] {
            let runs = self.root.join("project/.hack/.internal").join(family);
            if runs.try_exists().unwrap() {
                assert!(
                    runs.read_dir()
                        .unwrap()
                        .all(|entry| entry.unwrap().file_name() == ".gitignore")
                );
            }
        }
        for dir in ["direct/projects", "artifacts/direct-builds"] {
            let path = self.root.join("n/.hack-local").join(dir);
            if path.try_exists().unwrap() {
                assert!(path.read_dir().unwrap().next().is_none());
            }
        }
        assert!(!self.root.join("home/action").exists());
    }
}

#[test]
#[ignore = "requires installed Apple Silicon CLI, HACK_TEST_DIRECT_BUILDKIT and registry access"]
fn installed_pull_build_bases() {
    pull_build_bases(false);
}

#[test]
#[ignore = "requires installed TypeScript reference, HACK_TEST_DIRECT_BUILDKIT and registry access"]
fn reference_pull_build_bases() {
    pull_build_bases(true);
}

fn postgres_volume(project: &Project) -> (u64, u64) {
    let projects = project.root.join("n/.hack-local/direct/projects");
    let mut volumes = projects
        .read_dir()
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|dir| dir.symlink_metadata().unwrap().is_dir())
        .flat_map(|dir| dir.read_dir().unwrap())
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.symlink_metadata().unwrap().is_dir() && path.join("PG_VERSION").is_file()
        });
    let data = volumes.next().expect("PostgreSQL did not initialize");
    assert!(volumes.next().is_none(), "unexpected extra database");
    for file in [
        "PG_VERSION",
        "global/pg_control",
        "global/pg_filenode.map",
        "base/1/PG_VERSION",
    ] {
        let metadata = data
            .join(file)
            .symlink_metadata()
            .unwrap_or_else(|_| panic!("incomplete initialization: missing {file}"));
        assert!(metadata.is_file() && metadata.len() > 0);
    }
    let meta = data.symlink_metadata().unwrap();
    (meta.dev(), meta.ino())
}

#[test]
#[ignore = "requires the installed Apple Silicon CLI, Caddy and registry access"]
fn installed_failed_first_start_preserves_database() {
    assert_eq!((env::consts::OS, env::consts::ARCH), ("macos", "aarch64"));
    let name = "web-postgres";
    let mut project = Project::configured(name, |root| fixture::copy(fixture::WEB, root, false));
    project.frontend = Some(authored::Frontend::selected().expect("verified Caddy"));
    let sources = project.root.join("project");
    // Fail the dependency installer while its sibling is running initdb.
    guest_access(&sources, WEB_SOURCES, true);
    let failed = project.command(&["up", "-d", "--json"]).output().unwrap();
    assert_eq!(failed.status.code(), Some(1));
    let result: Value = serde_json::from_slice(&failed.stdout).unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["error"]["code"], "E_UNEXPECTED");
    project.run(&["down", "--json"]);
    project.quiet();
    let before = postgres_volume(&project);
    guest_access(&sources, WEB_SOURCES, false);
    project.run(&["up", "-d", "--json"]);
    let first = confirmed_boot(&project, name);
    assert_eq!(postgres_volume(&project), before);
    let initial_postmaster = check_storage(&project, name, true, false);
    project.run(&["down", "--json"]);
    project.quiet();
    project.run(&["up", "-d", "--offline", "--json"]);
    assert_ne!(confirmed_boot(&project, name), first);
    assert_ne!(
        check_storage(&project, name, false, false),
        initial_postmaster
    );
    project.run(&["down", "--json"]);
    project.quiet();
    assert_eq!(postgres_volume(&project), before);
    assert!(!project.root.join("home/action").exists());
}
