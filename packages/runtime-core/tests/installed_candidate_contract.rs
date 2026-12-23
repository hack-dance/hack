#![cfg(feature = "installed-candidate")]

use hack_runtime_core::Candidate;
use serde_json::Value;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

static NEXT_FIXTURE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "hack-installed-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT_FIXTURE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
    fn directory(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        path
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

// Runtime recovery scans the caller's process namespace. A sibling
// fixture spawning or reaping a process during that scan can correctly
// trigger stop_uncertain, even with a different candidate directory.
fn run_installed(command: &mut Command) -> Output {
    static PROCESS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = PROCESS.lock().unwrap_or_else(|e| e.into_inner());
    command.output().unwrap()
}

fn invoke(binary: &Path, home: &Path, cwd: &Path, args: &[&str]) -> Output {
    run_installed(
        Command::new(binary)
            .arg("--candidate-root")
            .arg(home)
            .args(args)
            .current_dir(cwd)
            .env_clear()
            .env("PATH", "/nonexistent")
            .env("HOME", cwd)
            .env("HACK_HOME", "/must-not-be-used")
            .env("DOCKER_HOST", "unix:///must-not-be-contacted"),
    )
}

#[test]
fn copied_installed_binary_uses_only_explicit_home_and_preserves_reexec_identity() {
    let fixture = Fixture::new();
    let bundle = fixture.directory("copied-bundle");
    let home = fixture.directory("stable-home");
    let cwd = fixture.directory("unrelated-cwd");
    let binary = bundle.join("hack-native");
    fs::copy(env!("CARGO_BIN_EXE_hack-native"), &binary).unwrap();
    let output = invoke(&binary, &home, &cwd, &["info", "--json"]);
    assert!(output.status.success(), "{output:?}");
    let identity: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(identity["channel"], "installed-candidate");
    assert_eq!(identity["checkout"], home.to_str().unwrap());
    assert_eq!(
        identity["state_root"],
        home.join(".hack-local").to_str().unwrap()
    );
    let executable = Path::new(identity["executable"].as_str().unwrap());
    assert_eq!(executable, binary);
    // The same executable/root pair passed by supervisors works after relocation.
    let version = invoke(
        executable,
        Path::new(identity["checkout"].as_str().unwrap()),
        &cwd,
        &["--version"],
    );
    assert!(version.status.success(), "{version:?}");
    assert!(
        String::from_utf8(version.stdout)
            .unwrap()
            .starts_with("hack-native ")
    );
    let plan = invoke(
        &binary,
        &home,
        &cwd,
        &["plan", "--project", cwd.to_str().unwrap(), "--json"],
    );
    assert!(plan.status.success(), "{plan:?}");
    assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&cwd).unwrap().count(), 0);
}

#[test]
fn quiescent_https_recovery_requires_exact_selectors_without_initializing_state() {
    let fixture = Fixture::new();
    let home = fixture.directory("private");
    let cwd = fixture.directory("cwd");
    for (owner, pid) in [
        ("wrong", "999999"),
        (
            "0000000000000000000000000000000000000000000000000000000000000000",
            "1",
        ),
    ] {
        let output = invoke(
            Path::new(env!("CARGO_BIN_EXE_hack-native")),
            &home,
            &cwd,
            &[
                "runtime",
                "recover-quiescent-https",
                "--expect-owner",
                owner,
                "--expect-configuration",
                "1111111111111111111111111111111111111111111111111111111111111111",
                "--expect-frontend-pid",
                pid,
                "--json",
            ],
        );
        assert!(!output.status.success());
        assert!(
            String::from_utf8(output.stderr)
                .unwrap()
                .contains("https_recovery_refused")
        );
        assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
    }
}

/// HACK-2477: the binary accepts every `runtime down` form, plain or `--force` in either
/// flag order, and refuses a repeated flag. On a home with no pool each form reports
/// `uninitialized` and creates nothing.
#[test]
fn runtime_down_forms_reach_down_and_change_nothing_without_a_pool() {
    let fixture = Fixture::new();
    let home = fixture.directory("home");
    let cwd = fixture.directory("cwd");
    let binary = Path::new(env!("CARGO_BIN_EXE_hack-native"));
    for args in [
        &["runtime", "down", "--json"][..],
        &["runtime", "down", "--force"][..],
        &["runtime", "down", "--force", "--json"][..],
        &["runtime", "down", "--json", "--force"][..],
    ] {
        let output = invoke(binary, &home, &cwd, args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        let status: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(status["phase"], "uninitialized", "{args:?}");
        assert!(status.get("interrupted_runs").is_none(), "{args:?}");
        assert!(output.stderr.is_empty(), "{args:?}: {output:?}");
        assert_eq!(fs::read_dir(&home).unwrap().count(), 0, "{args:?}");
    }
    for args in [
        &["runtime", "down", "--force", "--force"][..],
        &["runtime", "down", "--json", "--json"][..],
    ] {
        let output = invoke(binary, &home, &cwd, args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        let failure: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(failure["code"], "unsupported_command", "{args:?}");
        assert_eq!(fs::read_dir(&home).unwrap().count(), 0, "{args:?}");
    }
}

#[test]
fn installed_entrypoint_refuses_public_missing_relative_and_aliased_homes() {
    let fixture = Fixture::new();
    let home = fixture.directory("private");
    let alias = fixture.0.join("alias");
    symlink(&home, &alias).unwrap();
    let child = home.join("nested");
    fs::DirBuilder::new().mode(0o700).create(&child).unwrap();
    let public = fixture.directory("public");
    fs::set_permissions(&public, fs::Permissions::from_mode(0o755)).unwrap();
    let paths: [&Path; 5] = [
        &public,
        &alias,
        &alias.join("nested"),
        &fixture.0.join("absent"),
        Path::new("private"),
    ];
    for path in paths {
        let output = invoke(
            Path::new(env!("CARGO_BIN_EXE_hack-native")),
            path,
            &fixture.0,
            &["--version"],
        );
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert!(output.stdout.is_empty());
    }
    symlink(&public, home.join(".hack-local")).unwrap();
    assert_eq!(
        Candidate::discover_installed(&home).unwrap_err().code,
        "aliased_state"
    );
}

#[test]
fn installed_home_still_refuses_overlapping_source() {
    let fixture = Fixture::new();
    let home = fixture.directory("home");
    let candidate = Candidate::discover_installed(&home).unwrap();
    assert_eq!(
        candidate.plan(&home).unwrap_err().code,
        "overlapping_workspace"
    );
    assert_eq!(
        candidate.plan(&fixture.0).unwrap_err().code,
        "overlapping_workspace"
    );
}

#[test]
fn project_plan_reports_shared_start_refusals_without_runtime_effects() {
    use serde_json::json;
    let fixture = Fixture::new();
    let project = fixture.directory("project");
    let candidate = fixture.directory("candidate");
    let home = fixture.directory("fake-home");
    let config = fixture.directory("config");
    let state = fixture.directory("state");
    let cache = fixture.directory("cache");
    let data = fixture.directory("data");
    let empty_path = fixture.directory("empty-path");
    let image = format!("sha256:{}", "a".repeat(64));
    let base = json!({"image": image});
    let mut udp = base.clone();
    udp["ports"] = json!(["8787:3000/udp"]);
    let mut disabled_health = base.clone();
    disabled_health["healthcheck"] = json!({"disable":true});
    let mut limited = base.clone();
    limited["deploy"] = json!({"resources":{"limits":{"cpus":"2"}}});
    let cases = [
        (
            json!({"services":{"web":udp}}),
            Some("graph_port_publication"),
        ),
        (
            json!({"services":{"web":{"image":image,"ports":[{"target":3000,"published":8787,"protocol":"udp"}]}}}),
            Some("graph_port_publication"),
        ),
        (
            json!({"services":{"web":base,"worker":{"image":image,"profiles":["worker"],"ports":["8787:3000/udp"]}}}),
            None,
        ),
        (
            json!({"services":{"job":disabled_health}}),
            Some("graph_readiness"),
        ),
        (
            json!({"services":{"a":limited,"b":limited,"c":limited}}),
            Some("graph_budget"),
        ),
    ];
    for (document, expected) in cases {
        std::fs::write(
            project.join("compose.json"),
            serde_json::to_vec(&document).unwrap(),
        )
        .unwrap();
        let output = run_installed(
            Command::new(env!("CARGO_BIN_EXE_hack-native"))
                .arg("--candidate-root")
                .arg(&candidate)
                .args(["project", "plan", "--project"])
                .arg(&project)
                .args(["--file", "compose.json", "--json"])
                .env_clear()
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", &config)
                .env("XDG_STATE_HOME", &state)
                .env("XDG_CACHE_HOME", &cache)
                .env("XDG_DATA_HOME", &data)
                .env("HACK_DAEMON_AUTOSTART_DISABLE", "1")
                .env("HACK_NO_INTERACTIVE", "1")
                .env("PATH", &empty_path),
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        let refusals = report["start_refusals"].as_array().unwrap();
        if let Some(code) = expected {
            assert!(
                refusals.iter().any(|r| r["code"] == code),
                "missing {code}: {report}"
            );
            let refusal = refusals.iter().find(|r| r["code"] == code).unwrap();
            assert_eq!(refusal["message_fixed"], true);
            if code == "graph_port_publication" {
                assert_eq!(refusal["service"], "web");
                assert_eq!(
                    refusal["message"],
                    "Native publishes only TCP ports; keep UDP publication on the Compose backend."
                );
            }
        } else {
            assert!(refusals.is_empty(), "{refusals:?}");
        }
        assert_eq!(std::fs::read_dir(&candidate).unwrap().count(), 0);
    }
}

#[test]
fn preflight_readiness_and_cli_plan_fields_match_shared_fixtures() {
    use hack_runtime_core::{
        Candidate,
        project::{self, PlanOptions},
    };
    let fixture = Fixture::new();
    let project = fixture.directory("project");
    let candidate_root = fixture.directory("candidate");
    let candidate = Candidate::discover(&candidate_root).unwrap();
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/native-start-readiness.json"
    ))
    .unwrap();
    let image = format!("sha256:{}", "a".repeat(64));
    for case in cases {
        let mut compose = case["compose"].clone();
        for service in compose["services"].as_object_mut().unwrap().values_mut() {
            service["image"] = image.clone().into();
        }
        std::fs::write(
            project.join("compose.json"),
            serde_json::to_vec(&compose).unwrap(),
        )
        .unwrap();
        let profiles: Vec<String> = serde_json::from_value(
            case["profiles"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into(),
        )
        .unwrap();
        let report = project::plan(
            &candidate,
            PlanOptions {
                branch: None,
                project: &project,
                compose_file: Path::new("compose.json"),
                profiles: &profiles,
            },
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&report.start_readiness).unwrap(),
            case["goals"],
            "{}",
            case["name"]
        );
        // Snapshot exactly the reviewed fields the CLI's readiness/cache/route
        // helpers consume. The Bun suite feeds this same snapshot to those
        // helpers, so neither job needs the other language's toolchain.
        let snapshot: serde_json::Map<String, Value> = report.plan.services.iter().map(|(name, service)| {
            (name.clone(), serde_json::json!({
                "active": service.active,
                "one_shot": service.one_shot,
                "dependency_cache": service.dependency_cache.as_ref().map(|_| serde_json::json!({})),
                "routing": service.routing.as_ref().map(|route| serde_json::json!({"port": route.port})),
                "healthcheck": service.healthcheck.as_ref().map(|health| serde_json::json!({
                    "disabled": health.disabled,
                    "native_http": health.native_http.as_ref().map(|probe| serde_json::json!({"port": probe.port})),
                })),
            }))
        }).collect();
        assert_eq!(
            Value::Object(snapshot),
            case["reviewed_services"],
            "{}",
            case["name"]
        );
        assert_eq!(std::fs::read_dir(&candidate_root).unwrap().count(), 0);
    }
}

#[test]
fn plan_delivery_context_is_names_only_action_scoped_and_outside_identity() {
    let fixture = Fixture::new();
    let project = fixture.directory("project");
    let candidate = fixture.directory("candidate");
    let binary = Path::new(env!("CARGO_BIN_EXE_hack-native"));
    fs::write(project.join("compose.json"), serde_json::to_vec(&serde_json::json!({"services": {
        "app": {"image": format!("sha256:{}", "a".repeat(64)), "restart": "always", "environment": {"TOKEN": null}},
        "worker": {"image": format!("sha256:{}", "a".repeat(64)), "profiles": ["worker"], "restart": "always"}
    }})).unwrap()).unwrap();
    let base = [
        "project",
        "plan",
        "--project",
        project.to_str().unwrap(),
        "--file",
        "compose.json",
        "--json",
    ];
    let plain = invoke(binary, &candidate, &project, &base);
    assert!(plain.status.success());
    let plain: Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert_eq!(plain["start_refusals"], serde_json::json!([]));
    let mut flags = base.to_vec();
    flags.extend([
        "--start-managed-service",
        "app",
        "--start-managed-service",
        "worker",
    ]);
    let reviewed = invoke(binary, &candidate, &project, &flags);
    assert!(
        reviewed.status.success(),
        "{}",
        String::from_utf8_lossy(&reviewed.stderr)
    );
    let reviewed: Value = serde_json::from_slice(&reviewed.stdout).unwrap();
    assert_eq!(reviewed["plan_id"], plain["plan_id"]);
    assert_eq!(reviewed["plan"], plain["plan"]);
    // HACK-2324: managed delivery now starts without the engine restart policy,
    // so the action-scoped context produces no start refusal for `app`.
    assert_eq!(reviewed["start_refusals"], serde_json::json!([]));
    flags.extend(["--start-managed-service", "not-a-service"]);
    let unknown = invoke(binary, &candidate, &project, &flags);
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("invalid_start_review_context"));
    flags[1] = "capture";
    let capture = invoke(binary, &candidate, &project, &flags);
    assert!(!capture.status.success());
    assert!(String::from_utf8_lossy(&capture.stderr).contains("invalid_arguments"));
    assert_eq!(fs::read_dir(&candidate).unwrap().count(), 0);
}

#[test]
fn delivery_context_admits_the_full_compose_budget_and_oversized_files_refuse_before_context() {
    let fixture = Fixture::new();
    let project = fixture.directory("project");
    let candidate = fixture.directory("candidate");
    let image = format!("sha256:{}", "a".repeat(64));
    for count in [hack_runtime_core::project::MAX_COMPOSE_SERVICES, 130] {
        let services: serde_json::Map<String, Value> = (0..count)
        .map(|index| {
            (
                format!("service-{index}"),
                serde_json::json!({
                    "image": image, "profiles": if index == 0 { vec![] } else { vec!["optional"] },
                    "environment": {"TOKEN": null}
                }),
            )
        })
        .collect();
        fs::write(
            project.join("compose.json"),
            serde_json::to_vec(&serde_json::json!({"services": services})).unwrap(),
        )
        .unwrap();
        let mut args = vec![
            "project",
            "plan",
            "--project",
            project.to_str().unwrap(),
            "--file",
            "compose.json",
            "--json",
        ];
        // The CLI's first review has no delivery context. An over-budget project
        // stops there before the normalized review and cannot hit the context cap.
        if count == hack_runtime_core::project::MAX_COMPOSE_SERVICES {
            for name in services.keys() {
                args.extend(["--start-managed-service", name.as_str()]);
            }
        }
        let output = invoke(
            Path::new(env!("CARGO_BIN_EXE_hack-native")),
            &candidate,
            &project,
            &args,
        );
        if count == hack_runtime_core::project::MAX_COMPOSE_SERVICES {
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["start_refusals"], serde_json::json!([]));
            assert_eq!(report["plan"]["services"].as_object().unwrap().len(), count);
        } else {
            assert!(!output.status.success());
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["code"], "service_budget");
        }
        assert_eq!(fs::read_dir(&candidate).unwrap().count(), 0);
    }
}

/// HACK-3388 follow-up: CLI-level checks against the compiled `hack-native` executable for
/// pre-Phase-3 (`next.36`) homes left in `creating` (`runtime down` and `runtime up`) and for
/// non-legacy `hack-vmm` pools returned to `initializing` by `runtime recover` (`runtime down`).
#[test]
fn runtime_cli_handles_next36_creating_and_recovered_initializing_homes() {
    struct ShortHomeCleanup(PathBuf);
    impl Drop for ShortHomeCleanup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    let seed_creating_home =
        |fixture: &Fixture, label: &str, seed_id: u32, with_smolvm_row: bool| {
            let home = fixture.directory(label);
            let state_root = home.join(".hack-local");
            let pool_root = state_root.join("run/smolvm");
            let pool_home = pool_root.join("home");
            fs::create_dir_all(&pool_home).unwrap();
            fs::set_permissions(&state_root, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(&pool_root, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(&pool_home, fs::Permissions::from_mode(0o700)).unwrap();

            let token = format!(
                "{:08x}{:04x}0123456789abcdef0123",
                std::process::id(),
                seed_id
            );
            let prefix = &token[..12];
            let machine = format!("hack-{prefix}");
            #[cfg(target_os = "macos")]
            let short_home_parent = Path::new("/private/tmp");
            #[cfg(not(target_os = "macos"))]
            let short_home_parent = Path::new("/tmp");
            let short_home = short_home_parent.join(format!("hkl-{prefix}"));
            let _ = fs::remove_file(&short_home);
            symlink(&pool_home, &short_home).unwrap();
            let cleanup = ShortHomeCleanup(short_home.clone());

            let owner_json = serde_json::json!({
                "socket_layout": "compact-v1",
                "version": 1,
                "checkout": home.display().to_string(),
                "token": token,
                "machine": machine,
                "short_home": short_home.display().to_string(),
                "created": false,
                "phase": "creating",
                "process": null,
                "storage": null,
                "overlay": null,
                "guest_boot_id": null,
                "daemon_pid": null,
                "daemon_start": null,
                "rootfs_digest": null,
                "profile": "development"
            });
            let owner_path = pool_root.join("owner.json");
            fs::write(&owner_path, serde_json::to_vec_pretty(&owner_json).unwrap()).unwrap();
            fs::set_permissions(&owner_path, fs::Permissions::from_mode(0o600)).unwrap();

            #[cfg(target_os = "macos")]
            let db_path = pool_home.join("Library/Application Support/smolvm/server/smolvm.db");
            #[cfg(not(target_os = "macos"))]
            let db_path = pool_home.join(".local/share/smolvm/server/smolvm.db");

            if with_smolvm_row {
                fs::create_dir_all(db_path.parent().unwrap()).unwrap();
                let conn = rusqlite::Connection::open(&db_path).unwrap();
                conn.execute_batch("CREATE TABLE vms(name TEXT PRIMARY KEY, data BLOB NOT NULL)")
                    .unwrap();
                conn.execute(
                    "INSERT INTO vms VALUES (?1, ?2)",
                    rusqlite::params![&machine, b"{}".to_vec()],
                )
                .unwrap();
            }
            (home, db_path, machine, cleanup)
        };

    let fixture = Fixture::new();
    let cwd = fixture.directory("cwd");
    let binary = Path::new(env!("CARGO_BIN_EXE_hack-native"));

    // 1. `hack-native runtime down --json` on a `next.36` home left in `creating` recovers the
    //    verified legacy `smolvm.db` row and returns `initializing`, idempotently.
    let (legacy_down_home, legacy_db, legacy_machine, _legacy_down_cleanup) =
        seed_creating_home(&fixture, "legacy-down", 1, true);
    let output = invoke(
        binary,
        &legacy_down_home,
        &cwd,
        &["runtime", "down", "--json"],
    );
    assert!(
        output.status.success(),
        "expected legacy `runtime down --json` to succeed: {output:?}"
    );
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(status["phase"], "initializing");
    let conn = rusqlite::Connection::open(&legacy_db).unwrap();
    let remaining: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM vms WHERE name = ?1",
            rusqlite::params![&legacy_machine],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        remaining, 0,
        "legacy smolvm.db row must be deleted by CLI down"
    );

    // 2. Non-legacy `hack-vmm` creating home refuses `runtime down --json`, transitions to
    //    `initializing` via explicit `runtime recover --json`, and then succeeds on
    //    `runtime down --json` (skipping `verify_for_stop`/`verify_live`).
    let (non_legacy_home, _, _, _non_legacy_cleanup) =
        seed_creating_home(&fixture, "non-legacy", 2, false);
    let down_before = invoke(
        binary,
        &non_legacy_home,
        &cwd,
        &["runtime", "down", "--json"],
    );
    assert!(!down_before.status.success());
    let recover_out = invoke(
        binary,
        &non_legacy_home,
        &cwd,
        &["runtime", "recover", "--json"],
    );
    assert!(
        recover_out.status.success(),
        "expected explicit `runtime recover --json` to succeed: {recover_out:?}"
    );
    let recovered_status: Value = serde_json::from_slice(&recover_out.stdout).unwrap();
    assert_eq!(recovered_status["phase"], "initializing");

    let down_after = invoke(
        binary,
        &non_legacy_home,
        &cwd,
        &["runtime", "down", "--json"],
    );
    assert!(
        down_after.status.success(),
        "expected `runtime down --json` after recover to treat initializing pool as stopped: {down_after:?}"
    );
    let down_status: Value = serde_json::from_slice(&down_after.stdout).unwrap();
    assert_eq!(down_status["phase"], "initializing");

    // A fresh non-legacy initializing owner is already stopped even if no provider
    // executable or database was ever installed (distinct from explicit recovery).
    let (fresh_home, _, _, _fresh_cleanup) =
        seed_creating_home(&fixture, "never-created", 4, false);
    let owner_path = fresh_home.join(".hack-local/run/smolvm/owner.json");
    let mut owner: Value = serde_json::from_slice(&fs::read(&owner_path).unwrap()).unwrap();
    owner["phase"] = "initializing".into();
    fs::write(&owner_path, serde_json::to_vec(&owner).unwrap()).unwrap();
    let fresh_down = invoke(binary, &fresh_home, &cwd, &["runtime", "down", "--json"]);
    assert!(fresh_down.status.success(), "{fresh_down:?}");
    let fresh_status: Value = serde_json::from_slice(&fresh_down.stdout).unwrap();
    assert_eq!(fresh_status["phase"], "initializing");

    // 3. An unprepared next.36 home reaches a named preflight refusal through the actual
    //    CLI. This does not prove recovery: admission/artifact checks precede it. The
    //    portable provider::up regression separately requires the machine-create command.
    let (legacy_up_home, legacy_up_db, legacy_up_machine, _legacy_up_cleanup) =
        seed_creating_home(&fixture, "legacy-up", 3, true);
    let up_out = invoke(binary, &legacy_up_home, &cwd, &["runtime", "up", "--json"]);
    assert!(!up_out.status.success());
    let up_err: Value = serde_json::from_slice(&up_out.stderr).unwrap();
    let code = up_err["code"].as_str().unwrap();
    assert_ne!(
        code, "recovery_required",
        "legacy creating home must not fail with recovery_required on CLI `runtime up`: {up_err}"
    );
    assert_ne!(
        code, "foreign_state",
        "legacy creating home must not fail with foreign_state on CLI `runtime up`: {up_err}"
    );
    assert!(
        matches!(
            code,
            "admission_rejected" | "hack_vmm_unavailable" | "artifact_missing" | "network_tools"
        ),
        "unexpected CLI `runtime up` refusal code before boot: {up_err}"
    );
    let owner: Value = serde_json::from_slice(
        &fs::read(legacy_up_home.join(".hack-local/run/smolvm/owner.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        owner["phase"], "creating",
        "preflight must leave the interrupted owner unchanged"
    );
    let remaining: i64 = rusqlite::Connection::open(legacy_up_db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM vms WHERE name = ?1",
            rusqlite::params![legacy_up_machine],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 1, "preflight refusal must retain the legacy row");
}
