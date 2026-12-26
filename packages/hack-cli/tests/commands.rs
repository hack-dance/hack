//! Invoke the real entry point with no Bun executable, no runtime helper and
//! no compatibility handler. Assert the result, selected checkout and streams.
mod common;
#[path = "commands/legacy.rs"]
mod legacy;
use common::Fixture;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::symlink,
    path::Path,
    process::{Command, Output},
};

fn json_output(output: Output, code: i32) -> Value {
    assert_eq!(output.status.code(), Some(code), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}
fn project(root: &Path) {
    fs::create_dir_all(root.join(".hack")).unwrap();
    fs::write(
        root.join(".hack/hack.config.json"),
        br#"{
        "schema_version":1,"name":"example","services":{"web":{"image":"example/web:1"}},
        "routes":{"http":{"app":{"hostname":"project","service":"web","port":8080}}}
    }"#,
    )
    .unwrap();
}
fn validation(f: &Fixture, root: &Path) -> Command {
    let mut command = f.cmd();
    command
        .env("HACK_RUNTIME_BACKEND", "native")
        .env("HACK_HOME", f.path.join("settings"))
        .env("GIT_DIR", f.path.join("not-a-repository"))
        .args(["config", "validate", "--json", "--path"])
        .arg(root);
    command
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn ps_before_setup_preserves_the_information_stream_and_json_envelope() {
    let f = Fixture::new();
    let root = f.path.join("checkout");
    project(&root);
    let home = f.path.join("native");
    f.script("hack-native", "touch invoked; exit 88");
    let command = || {
        let mut cmd = f.cmd();
        cmd.env("HACK_RUNTIME_BACKEND", "native")
            .env("HACK_NATIVE_HOME", &home)
            .args(["ps", "--path"])
            .arg(&root);
        cmd
    };
    let text = command().output().unwrap();
    let note = "The native runtime is not set up yet. Run hack native setup, then hack up.";
    let table = "SERVICE  ADDRESS  STATE\n\n0 services\n";
    assert!(text.status.success() && text.stderr.is_empty(), "{text:?}");
    assert_eq!(text.stdout, format!("{note}\n{table}").as_bytes());
    let plain = command().env("HACK_LOGGER", "plain").output().unwrap();
    assert!(plain.status.success());
    assert_eq!(plain.stdout, table.as_bytes());
    assert_eq!(plain.stderr, format!("INFO: {note}\n").as_bytes());
    let report = json_output(command().arg("--json").output().unwrap(), 0);
    assert_eq!(
        report,
        json!({"ok":true,"data":{
            "backend":"native","status":"runtime_not_set_up",
            "run":null,"phase":null,"items":[]
        }})
    );
    assert!(!home.exists() && !root.join(".hack/.internal").exists());
    assert!(!f.path.join("invoked").exists());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn down_never_creates_a_home_or_discards_a_retained_owner() {
    let f = Fixture::new();
    let root = f.path.join("checkout");
    project(&root);
    let home = f.path.join("native");
    f.script("hack-native", "touch invoked; exit 88");
    let command = || {
        let mut cmd = f.cmd();
        cmd.env("HACK_RUNTIME_BACKEND", "native")
            .env("HACK_NATIVE_HOME", &home)
            .args(["down", "--path"])
            .arg(&root);
        cmd
    };
    let text = command().output().unwrap();
    assert!(text.status.success() && text.stderr.is_empty(), "{text:?}");
    assert!(text.stdout.starts_with(b"Nothing to recover:"));
    assert!(!home.exists() && !root.join(".hack/.internal").exists());
    for (value, expected) in [
        ("999", "Compose startup timeout"),
        ("300001", "Native authored startup"),
        ("3600001", "Compose startup timeout"),
    ] {
        let rejected = json_output(
            command()
                .env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", value)
                .args(["--recover", "--json"])
                .output()
                .unwrap(),
            1,
        );
        assert_eq!(rejected["error"]["code"], "E_USAGE");
        assert!(
            rejected["error"]["message"]
                .as_str()
                .unwrap()
                .starts_with(expected)
        );
        assert!(!home.exists() && !root.join(".hack/.internal").exists());
    }
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    let report = command()
        .env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "300000")
        .args(["--recover", "--json", "--branch", "feature/a"])
        .output()
        .unwrap();
    assert!(report.status.success(), "{report:?}");
    assert!(report.stderr.starts_with(b"INFO: Nothing to recover:"));
    let data = serde_json::from_slice::<Value>(&report.stdout).unwrap();
    assert_eq!(data["ok"], true);
    assert_eq!(data["data"]["outcome"], "nothing_retained");
    assert_eq!(data["data"]["composeProject"], "example--feature/a");
    assert_eq!(
        data["data"]["services"],
        json!({"started":[],"completed":[],"stopped":[],"failed":[]})
    );
    assert!(data["data"]["durationMs"].is_u64());
    let runs = root.join(".hack/.internal/native-authored-runs");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&runs)
        .unwrap();
    fs::write(runs.join("generation.start.json"), b"retained").unwrap();
    f.script("hack-cli-compat", "exit 74");
    assert_eq!(command().status().unwrap().code(), Some(74));
    assert_eq!(
        fs::read(runs.join("generation.start.json")).unwrap(),
        b"retained"
    );
    assert!(!f.path.join("invoked").exists());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn direct_down_records_once_and_pauses_only_the_matching_manual_branch() {
    let f = Fixture::new();
    let root = f.path.join("checkout");
    project(&root);
    f.script("hack-native", "touch invoked;exit 88");
    f.script("hack-cli-compat", "echo full >> handoffs;exit 74");
    let native = f.path.join("native");
    let managed = f.path.join("managed");
    let caller = f.path.join(".hack");
    let run = || {
        let mut c = f.cmd();
        c.env("HACK_CANDIDATE_ENTRYPOINT", "1")
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_CLI_HOME", &managed)
            .env("HACK_CANDIDATE_NATIVE_HOME", &native)
            .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
            .env("HACK_ORIGIN", "app")
            .env("CODEX_CI", "1")
            .env("HACK_GLOBAL_CONFIG_PATH", caller.join("other.json"))
            .args(["down", "--json", "--branch", "Feature/A", "--path"])
            .arg(&root);
        c
    };
    fs::create_dir(&managed).unwrap();
    let file = managed.join("activity.jsonl");
    let registry = managed.join("projects.json");
    let mut row = json!({"id":"r","name":"Registered_Name","repoRoot":root,"projectDir":root.join(".hack"),
        "projectDirName":".hack","createdAt":"then"});
    let save = |row: &Value| {
        fs::write(
            &registry,
            serde_json::to_vec(&json!({"version":1,"projects":[row]})).unwrap(),
        )
        .unwrap()
    };
    save(&row);
    let first = run().output().unwrap();
    assert!(first.status.success(), "{first:?}");
    let log = fs::read_to_string(&file).unwrap();
    assert_eq!(log.lines().count(), 1);
    let record: Value = serde_json::from_str(&log).unwrap();
    assert_eq!(record["project"], "registered_name");
    assert_eq!(record["branch"], "feature-a");
    assert_eq!(record["origin"], "app");
    assert_eq!(record["outcome"], "ok");
    assert!(!log.contains(root.to_str().unwrap()));
    let failed = run()
        .env("HACK_ORIGIN", "")
        .env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "999")
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1));
    let log = fs::read_to_string(&file).unwrap();
    assert_eq!(log.lines().count(), 2);
    let failed: Value = serde_json::from_str(log.lines().nth(1).unwrap()).unwrap();
    assert_eq!(failed["error_code"], "E_USAGE");
    assert_eq!(failed["origin"], "agent");
    assert_eq!(
        run()
            .env("HACK_AUTOSTART_LOGIN", "1")
            .status()
            .unwrap()
            .code(),
        Some(74)
    );
    // An unattended login still uses its own handler. A manual down sweeps
    // background journals and can pause the same registered instance.
    use std::os::unix::fs::DirBuilderExt;
    let store = managed.join("commands");
    fs::DirBuilder::new().mode(0o700).create(&store).unwrap();
    let swept = run().output().unwrap();
    assert!(swept.status.success(), "{swept:?}");
    let next = fs::read_to_string(&file).unwrap();
    assert!(next.starts_with(&log));
    assert_eq!(next.lines().count(), 3);
    assert!(fs::read_dir(&store).unwrap().next().is_none());
    fs::remove_dir(store).unwrap();
    row["autostart"] =
        json!({"paused":false,"branch":"feature-a","lastResult":null,"lastAttemptBootId":null});
    save(&row);
    let stopped = run().output().unwrap();
    assert!(stopped.status.success());
    assert!(stopped.stderr.starts_with(b"INFO: Nothing to recover:"));
    let paused: Value = serde_json::from_slice(&stopped.stdout).unwrap();
    assert_eq!(paused["data"]["outcome"], "nothing_retained");
    let read_registry = || serde_json::from_slice::<Value>(&fs::read(&registry).unwrap()).unwrap();
    let mut expected = row.clone();
    expected["autostart"]["paused"] = json!(true);
    assert_eq!(read_registry()["projects"][0], expected);
    let manual = fs::read_to_string(&file).unwrap();
    assert!(manual.starts_with(&next));
    assert_eq!(manual.lines().count(), 4);
    let event: Value = serde_json::from_str(manual.lines().last().unwrap()).unwrap();
    assert_eq!(event["outcome"], "ok");
    row["autostart"]["branch"] = json!("feature-b");
    save(&row);
    assert!(run().output().unwrap().status.success());
    assert_eq!(read_registry()["projects"][0], row);
    assert_eq!(fs::read_to_string(&file).unwrap().lines().count(), 5);
    assert_eq!(
        fs::read_to_string(f.path.join("handoffs")).unwrap(),
        "full\n"
    );
    fs::remove_file(registry).unwrap();
    fs::remove_file(file.clone()).unwrap();
    fs::create_dir(file).unwrap();
    assert!(run().output().unwrap().status.success());
    assert!(!caller.join("activity.jsonl").exists());
    assert!(
        !native.exists()
            && !root.join(".hack/.internal").exists()
            && !f.path.join("invoked").exists()
    );
}

#[test]
fn public_help_and_version_have_no_runtime_or_path_dependency() {
    let f = Fixture::new();
    for args in [&["exec", "--help"], &["help", "exec"]] {
        let out = f.cmd().env("PATH", "").args(args).output().unwrap();
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
        assert!(String::from_utf8(out.stdout).unwrap().contains("hack exec"));
    }
    let report = json_output(
        f.cmd()
            .env("PATH", "")
            .args(["version", "--json"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(report["data"]["schema"], "hack.version.v1");
    assert_eq!(report["data"]["binary_path"], f.binary.to_str().unwrap());
}

#[test]
fn agent_text_and_standard_mcp_preview_have_no_install_side_effects() {
    let f = Fixture::new();
    for args in [vec!["agent", "patterns"], vec!["agent", "prime", "--check"]] {
        let out = f.cmd().env("PATH", "").args(args).output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty());
        assert!(out.stdout.ends_with(b"\n"));
    }
    let preview = |scope: &str| {
        let mut cmd = f.cmd();
        cmd.env("PATH", "").args(["mcp", "print", "--scope", scope]);
        cmd
    };
    let project = f.path.join("Work Space");
    let all = preview("project")
        .args(["--all", "--cursor", "--path", "new/../Work Space"])
        .output()
        .unwrap();
    assert!(all.status.success());
    let printed = String::from_utf8(all.stdout).unwrap();
    let snippets = printed.split("\n\n").collect::<Vec<_>>();
    assert_eq!(snippets.len(), 3);
    let cursor: Value = serde_json::from_str(snippets[0]).unwrap();
    let claude: Value = serde_json::from_str(snippets[1]).unwrap();
    assert_eq!(
        cursor["mcpServers"]["hack"]["args"],
        json!(["mcp", "serve"])
    );
    assert_eq!(claude["mcpServers"]["hack"]["type"], "stdio");
    assert!(snippets[2].contains("[mcp_servers.hack]"));
    assert_eq!(
        String::from_utf8(all.stderr).unwrap(),
        format!(
            "cursor -> {0}/.cursor/mcp.json\nclaude -> {0}/.mcp.json\ncodex -> {0}/.codex/config.toml\n",
            project.display()
        )
    );
    assert!(!project.exists());
    let missing = preview("user")
        .arg("--claude")
        .env("HOME", "relative")
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert!(missing.stdout.is_empty());
    assert!(
        String::from_utf8(missing.stderr)
            .unwrap()
            .starts_with("claude: HOME is not set")
    );
    assert!(!f.path.join(".claude.json").exists());
    f.script("hack-cli-compat", "exit 61");
    let explicit = preview("user")
        .args(["--claude", "--bundle", "other", "--cli", "hack-next"])
        .output()
        .unwrap();
    assert_eq!(explicit.status.code(), Some(1));
    assert!(explicit.stdout.is_empty());
    assert!(
        String::from_utf8(explicit.stderr)
            .unwrap()
            .contains("MCP bundle directory")
    );
    assert!(!f.path.join(".claude.json").exists());
}

#[test]
fn checkouts_have_local_overlays_and_the_machine_route_selection() {
    let f = Fixture::new();
    project(&f.path);
    let nested = f.path.join("src");
    fs::create_dir(&nested).unwrap();
    fs::create_dir(f.path.join("settings")).unwrap();
    fs::write(
        f.path.join("settings/hack.config.json"),
        br#"{"default_domain":"local.test"}"#,
    )
    .unwrap();
    let local = f.path.join(".hack/hack.local.json");
    fs::write(
        &local,
        br#"{"schema_version":1,"environment":{"default_overlay":"qa"}}"#,
    )
    .unwrap();
    let report = json_output(validation(&f, &nested).output().unwrap(), 0);
    assert_eq!(report["local_resolution"]["origin"], "checkout_local");
    assert_eq!(report["local_resolution"]["overlay"], "qa");
    assert_eq!(report["routing_resolution"]["domain"], "local.test");
    assert_eq!(report["native_start"]["unsupported"], json!(["routes"]));
    assert!(
        report["native_start"]["message"]
            .as_str()
            .unwrap()
            .contains("native HTTPS")
    );
    let report = json_output(
        validation(&f, &nested)
            .args(["--env", "base", "--domain", "other.test"])
            .env("HACK_NATIVE_CADDY_BINARY", "/fixture/example")
            .env("HACK_NATIVE_CADDY_SHA256", "a".repeat(64))
            .env("HACK_NATIVE_HTTPS_PORT", "18443")
            .output()
            .unwrap(),
        0,
    );
    assert!(report.get("native_start").is_none());
    assert_eq!(report["local_resolution"]["origin"], "explicit");
    assert_eq!(report["local_resolution"]["overlay"], Value::Null);
    assert_eq!(report["routing_resolution"]["domain"], "other.test");

    fs::write(
        &local,
        br#"{"schema_version":1,"environment":{"default_overlay":"invalid=value"}}"#,
    )
    .unwrap();
    let error = json_output(validation(&f, &nested).output().unwrap(), 1);
    assert_eq!(error["ok"], false);
    assert_eq!(error["diagnostics"][0]["document"], "checkout_local");
    assert!(!error.to_string().contains("invalid=value"));
}

#[test]
fn conflicting_inputs_are_refused_and_redirected_or_converting_files_need_the_resolver() {
    let f = Fixture::new();
    project(&f.path);
    f.script("hack-cli-compat", "exit 73");
    let verify = || {
        assert_eq!(
            validation(&f, &f.path).output().unwrap().status.code(),
            Some(73)
        )
    };
    let compose = f.path.join(".hack/docker-compose.yml");
    fs::write(&compose, "services: {}\n").unwrap();
    let failure = json_output(validation(&f, &f.path).output().unwrap(), 1);
    assert_eq!(failure["transport_version"], 1);
    assert_eq!(failure["error"]["code"], "E_NATIVE_PROJECT_CONFLICT");
    fs::remove_file(&compose).unwrap();
    let local = f.path.join(".hack/hack.local.json");
    symlink("hack.config.json", &local).unwrap();
    verify();
    fs::remove_file(&local).unwrap();
    fs::create_dir_all(f.path.join(".hack/.internal/legacy-compose-adoption-v1")).unwrap();
    verify();
}

#[test]
fn verifies_primary_checkout_and_a_linked_worktrees_branch() {
    let f = Fixture::new();
    let primary = f.path.join("primary");
    let other = f.path.join("linked");
    project(&primary);
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .env_clear()
            .current_dir(&primary)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &f.path)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    };
    git(&["init", "-b", "main"]);
    git(&["add", ".hack/hack.config.json"]);
    git(&["commit", "-m", "test: add fixture project"]);
    git(&[
        "worktree",
        "add",
        "-b",
        "feature/api",
        other.to_str().unwrap(),
    ]);
    fs::write(
        primary.join(".hack/hack.local.json"),
        br#"{"schema_version":1,"environment":{"default_overlay":"shared"}}"#,
    )
    .unwrap();
    let report = json_output(validation(&f, &other).output().unwrap(), 0);
    assert_eq!(report["local_resolution"]["origin"], "primary_local");
    assert_eq!(report["local_resolution"]["overlay"], "shared");
    assert_eq!(report["routing_resolution"]["branch"], "feature-api");
    assert!(
        report["native_start"]["message"]
            .as_str()
            .unwrap()
            .contains("linked worktree")
    );
    fs::write(
        primary.join(".hack/hack.env.shared.local.yaml"),
        "values: {}\n",
    )
    .unwrap();
    fs::write(
        primary.join(".hack/hack.env.primary-only.yaml"),
        "values: {}\n",
    )
    .unwrap();
    let overlays = || {
        let mut cmd = f.cmd();
        cmd.args(["env", "overlay", "list", "--path"]).arg(&other);
        cmd
    };
    let list = json_output(overlays().arg("--json").output().unwrap(), 0);
    let rows = list["data"]["overlays"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "shared");
    assert_eq!(
        rows[0]["inherited_local_path"],
        primary
            .join(".hack/hack.env.shared.local.yaml")
            .to_str()
            .unwrap()
    );
    assert_eq!(rows[0]["inherited_local_exists"], true);
    assert_eq!(rows[0]["default"], true);
    assert_eq!(
        overlays().env("CI", "true").output().unwrap().stdout,
        b"No env overlays.\n"
    );
    fs::remove_file(primary.join(".hack/hack.env.shared.local.yaml")).unwrap();
    let metadata = || {
        let result = json_output(
            f.cmd()
                .args(["config", "plan", "--json", "--path"])
                .arg(&other)
                .output()
                .unwrap(),
            0,
        );
        assert_eq!(result["local_resolution"]["overlay"], "shared");
        assert!(!result.to_string().contains("SYNTHETIC_"));
        result["environment_plan"]["workloads"]["web"].clone()
    };
    let local = primary.join(".hack/hack.env.local.yaml");
    fs::write(&local,"version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    DB: {secure: SYNTHETIC_PRIMARY}\n").unwrap();
    assert_eq!(metadata()["DB"]["secret"], true);
    // The same name, once tracked, is a shared overlay. It can no longer
    // grant primary checkout values to this worktree's local base.
    git(&["add", ".hack/hack.env.local.yaml"]);
    assert!(metadata().get("DB").is_none());
    fs::write(primary.join(".hack/hack.env.default.local.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  web:\n    DB: {secure: SYNTHETIC_TRACKED}\n").unwrap();
    assert_eq!(metadata()["DB"]["scope"], "web");
    fs::write(other.join(".hack/hack.env.shared.local.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    DB: SYNTHETIC_CHECKOUT\n").unwrap();
    assert_eq!(
        metadata()["DB"],
        json!({"kind":"managed","key":"DB","scope":"global","secret":false})
    );
    for (key, value) in [("CI", "true"), ("HACK_EXECUTION_MODE", "slim")] {
        let report = json_output(validation(&f, &other).env(key, value).output().unwrap(), 0);
        assert_eq!(report["local_resolution"]["origin"], "project");
        assert!(report["routing_resolution"].get("branch").is_none());
    }
}

#[test]
fn invalid_alias_cleanup_flags_never_start_a_runtime() {
    let f = Fixture::new();
    let output = f
        .cmd()
        .args([
            "native",
            "temp-aliases",
            "--include-unverified-volumes",
            "--json",
        ])
        .output()
        .unwrap();
    let report = json_output(output, 1);
    assert_eq!(report["error"]["code"], "E_USAGE");
}

#[cfg(target_os = "linux")]
#[test]
fn disk_audit_before_setup_leaves_the_native_home_absent() {
    let f = Fixture::new();
    f.script("hack-native", "exit 95");
    f.script("hack-cli-compat", "exit 81");
    let home = f.path.join("unset-home");
    let msg = "Native runtime request failed (invalid_candidate_home); inspect owned state before retrying. Runtime: Candidate home must already exist.";
    for args in [["native", "disk-usage"], ["doctor", "--disk"]] {
        let mut run = f.cmd();
        run.env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
            .env("HACK_NATIVE_HOME", &home)
            .args(args);
        let human = run.output().unwrap();
        assert!(human.stdout.is_empty());
        assert_eq!(human.status.code(), Some(1));
        assert_eq!(
            String::from_utf8(human.stderr).unwrap(),
            format!("ERROR: {msg}\n")
        );
        let report = json_output(run.arg("--json").output().unwrap(), 1);
        assert_eq!(
            report,
            json!({"ok":false,"error":{"code":"E_UNEXPECTED","message":msg}})
        );
        assert!(!home.exists());
    }
}

#[test]
fn runtime_inspections_use_the_shared_rust_library() {
    let f = Fixture::new();
    f.script("hack-native", "exit 95");
    let home = f.path.join("private-home");
    fs::create_dir(&home).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    let inspect = |action: &str| {
        json_output(
            f.cmd()
                .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
                .env("HACK_NATIVE_HOME", &home)
                .args(["native", action, "--json"])
                .output()
                .unwrap(),
            0,
        )
    };
    assert_eq!(
        inspect("temp-aliases"),
        json!({"dangling":[],"removed":[],"uncertainVolume":[],"incomplete":false})
    );
    assert_eq!(
        inspect("disk-usage")["data"]["scope"],
        "native-home-host-files"
    );
    let audit = |args: &[&str]| {
        f.cmd()
            .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
            .env("HACK_NATIVE_HOME", &home)
            .env("HACK_RUNTIME_BACKEND", "native")
            .args(["doctor", "--disk"])
            .args(args)
            .output()
            .unwrap()
    };
    let result = json_output(audit(&["--json"]), 0);
    let data = &result["data"];
    assert_eq!(data["engine"], "native");
    assert_eq!(data["engine_source"], "environment");
    let checks = data["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["id"], "native disk usage");
    assert_eq!(checks[0]["scope"], "machine");
    assert_eq!(checks[0]["status"], "ok");
    assert_eq!(checks[0]["detail"], "0 B allocated · 0 B logical");
    let human = audit(&[]);
    assert!(human.status.success());
    assert_eq!(
        String::from_utf8(human.stdout).unwrap(),
        "Native home disk usage · 0 B allocated · 0 B logical\n"
    );
    assert_eq!(
        json_output(audit(&["--fix", "--json"]), 1)["error"]["code"],
        "E_USAGE"
    );
    assert_eq!(fs::read_dir(home).unwrap().count(), 0);
}

#[test]
fn version_reports_the_public_slim_wrapper_and_retains_relocated_brew_kegs() {
    let f = Fixture::new();
    let real = f.path.join("hack-real");
    fs::rename(&f.binary, &real).unwrap();
    f.script("hack", "exit 92");
    f.script("hack-cli-compat", "exit 93");
    let run = |binary: &std::path::Path| {
        json_output(
            std::process::Command::new(binary)
                .env_clear()
                .current_dir(&f.path)
                .args(["version", "--json"])
                .output()
                .unwrap(),
            0,
        )
    };
    assert_eq!(
        run(&real)["data"]["binary_path"],
        f.binary.to_str().unwrap()
    );
    let keg = f.path.join("opt/homebrew/Cellar/hack/4.3.0/bin");
    fs::create_dir_all(&keg).unwrap();
    let path = keg.join("hack");
    fs::copy(&real, &path).unwrap();
    assert_eq!(run(&path)["data"]["install_kind"], "homebrew");
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn unsupported_setup_and_recover_preserve_platform_details_without_a_helper() {
    let f = Fixture::new();
    for action in ["setup", "recover"] {
        let result = json_output(
            f.cmd().args(["native", action, "--json"]).output().unwrap(),
            1,
        );
        assert_eq!(result["error"]["code"], "E_UNSUPPORTED_PLATFORM");
        assert_eq!(
            result["error"]["detail"],
            json!({"platform":"linux","arch":"x64"})
        );
    }
}

#[test]
fn config_get_preserves_plain_text_and_structured_values_without_a_companion() {
    let f = Fixture::new();
    let path = f.path.join("settings.json");
    fs::write(
        &path,
        br#"{
        "controlPlane":{"extensions":{"dance.hack.tools":{"enabled":true}}},
        "data":{"z":"text\n","nested.key":null,"a":[false,2]}
    }"#,
    )
    .unwrap();
    let get = |args: &[&str]| {
        f.cmd()
            .env("HACK_GLOBAL_CONFIG_PATH", &path)
            .env("PATH", "")
            .args(["config", "get", "--global"])
            .args(args)
            .output()
            .unwrap()
    };
    let text = get(&["data.z"]);
    assert!(text.status.success(), "{text:?}");
    assert_eq!(text.stdout, b"text\n\n");
    assert_eq!(
        json_output(get(&[r"data.nested\.key", "--json"]), 0),
        json!({"ok":true,"data":{"value":null}})
    );
    assert_eq!(
        get(&[r#"controlPlane["dance.hack.tools"].enabled"#]).stdout,
        b"true\n"
    );
    let object = get(&["data"]);
    assert_eq!(
        std::str::from_utf8(&object.stdout).unwrap(),
        "{\n  \"z\": \"text\\n\",\n  \"nested.key\": null,\n  \"a\": [\n    false,\n    2\n  ]\n}\n"
    );
    assert_eq!(
        json_output(get(&["data.a.0", "--json"]), 1),
        json!({"ok":false,"error":{"code":"E_CONFIG_INVALID","message":"Key not found: data.a.0"}})
    );
    assert_eq!(
        json_output(get(&["data", "--path", ".", "--json"]), 1)["error"]["code"],
        "E_USAGE"
    );
    fs::remove_file(&path).unwrap();
    assert_eq!(
        json_output(get(&["data", "--json"]), 1)["error"]["code"],
        "E_CONFIG_INVALID"
    );
}

#[test]
fn engine_get_distinguishes_the_configured_value_from_the_active_engine() {
    let f = Fixture::new();
    let root = f.path.join("repo");
    project(&root);
    let global = f.path.join("settings.json");
    fs::write(&global, br#"{"runtime":{"engine":"native"}}"#).unwrap();
    let read = |options: &[&str]| {
        let mut cmd = f.cmd();
        cmd.env("HACK_GLOBAL_CONFIG_PATH", &global)
            .args(["config", "get", "runtime.engine", "--path"])
            .arg(&root)
            .args(options);
        cmd
    };
    let data = json_output(read(&["--json"]).output().unwrap(), 0);
    assert_eq!(
        data["data"],
        json!({"engine":"native","engine_source":"global","configured":null,"native_available":false,"native_preview":true})
    );
    fs::write(
        root.join(".hack/hack.config.json"),
        br#"{"runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    fs::write(root.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
    let effective = json_output(
        read(&["--json"])
            .env("HACK_RUNTIME_BACKEND", "native")
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(effective["data"]["engine_source"], "environment");
    assert_eq!(effective["data"]["configured"], "compose");
    assert_eq!(effective["data"]["engine"], "native");
    let text = read(&[])
        .env("HACK_RUNTIME_BACKEND", "native")
        .output()
        .unwrap();
    assert_eq!(text.stdout, b"compose\n");
    assert!(text.stderr.is_empty());
    assert_eq!(
        json_output(read(&["--json"]).output().unwrap(), 0)["data"]["engine_source"],
        "project"
    );
    fs::remove_file(&global).unwrap();
    fs::remove_file(root.join(".hack/hack.config.json")).unwrap();
    let absent = json_output(read(&["--json"]).output().unwrap(), 0);
    assert_eq!(absent["data"]["engine_source"], "default");
    assert_eq!(absent["data"]["engine"], "compose");
    assert!(!f.path.join(".hack/projects.json").exists());
}

// Installation admission comes from the real provider. Unsupported hosts
// exercise the decoder separately and must never run the installer.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn malformed_installation_result_is_an_unconfirmed_setup_without_replay() {
    let f = Fixture::new();
    f.script(
        "hack-native",
        r#"echo attempt >> "$HOME/attempts"
printf '%s' '{"status":"installed","builder":"reused"'"#,
    );
    let out = f
        .cmd()
        .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
        .env("HACK_NATIVE_HOME", f.path.join("uninitialized"))
        .args([
            "native",
            "setup",
            "--engine-archive",
            "offline",
            "--network-tools-directory",
            "tools",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    let errors = String::from_utf8(out.stderr).unwrap();
    assert!(errors.ends_with("ERROR: E_STARTUP_INCOMPLETE: Could not confirm the native setup result. No request was replayed.\n"),"{errors}");
    assert!(!errors.contains("Could not write Hack output"));
    assert_eq!(
        fs::read_to_string(f.path.join("attempts")).unwrap(),
        "attempt\n"
    );
}

#[test]
fn symlinked_archive_launcher_uses_only_its_physical_companion() {
    let f = Fixture::new();
    let archive = f.path.join("release bundle");
    let links = f.path.join("bin");
    fs::create_dir(&archive).unwrap();
    fs::create_dir(&links).unwrap();
    fs::rename(&f.binary, archive.join("hack-rust")).unwrap();
    f.script(
        "release bundle/hack",
        r#"test "$*" = "x compatibility-probe"
printf 'archive companion\n'"#,
    );
    f.script("bin/hack-cli-compat", "exit 73");
    let link = links.join("hack");
    symlink("../release bundle/hack-rust", &link).unwrap();
    let run = || {
        Command::new(&link)
            .env_clear()
            .current_dir(&f.path)
            .args(["x", "compatibility-probe"])
            .output()
            .unwrap()
    };
    let reply = run();
    assert!(reply.status.success(), "{reply:?}");
    assert_eq!(reply.stdout, b"archive companion\n");
    fs::remove_file(archive.join("hack")).unwrap();
    assert_eq!(run().status.code(), Some(127));
    let handshake = Command::new(&link)
        .env_clear()
        .arg(hack_lifecycle_supervisor::HANDSHAKE)
        .output()
        .unwrap();
    assert!(handshake.status.success());
    assert_eq!(
        handshake.stdout,
        format!("{}\n", hack_lifecycle_supervisor::VERSION).as_bytes()
    );
}

#[test]
fn packaged_validation_checks_its_physical_compiler_without_searching_path() {
    let f = Fixture::new();
    project(&f.path);
    f.script("hack-cli-compat", "exit 73");
    let path = f.path.join("bin");
    fs::create_dir(&path).unwrap();
    f.script(
        "bin/hack-config-compiler",
        "echo wrong > wrong-compiler; exit 92",
    );
    let check = |code: Option<&str>| {
        let mut file = f.cmd();
        file.args([
            "config",
            "validate",
            "--file",
            ".hack/hack.config.json",
            "--json",
        ]);
        for mut cmd in [validation(&f, &f.path), file] {
            let result = json_output(
                cmd.env("PATH", &path).output().unwrap(),
                i32::from(code.is_some()),
            );
            assert_eq!(result["ok"], code.is_none(), "{result}");
            if let Some(code) = code {
                assert_eq!(result["error"]["code"], code, "{result}");
            }
            assert!(!f.path.join("wrong-compiler").exists());
        }
    };
    check(Some("E_COMPILER_MISSING"));
    let name = "hack-config-compiler";
    f.script(name, "printf 'truncated secret sentinel'");
    check(Some("E_COMPILER_RESPONSE"));
    let mut bad = hack_config_compiler::protocol();
    bad["transport_version"] = json!(2);
    f.script(name, &format!("printf '%s' '{bad}'"));
    check(Some("E_COMPILER_VERSION"));
    f.script(
        name,
        &format!(
            r##"test "$#" = 1
test "$1" = --protocol
test "$PATH" = /usr/bin:/bin
test -z "${{HACK_HOME-}}"
printf '%s' '{}'"##,
            hack_config_compiler::protocol()
        ),
    );
    check(None);
}

#[test]
fn candidate_uses_the_callers_engine_to_select_the_global_settings_home() {
    let f = Fixture::new();
    let caller = f.path.join("caller.json");
    let cli = f.path.join("candidate");
    fs::create_dir(&cli).unwrap();
    fs::write(
        cli.join("hack.config.json"),
        br#"{"test":"candidate","runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    fs::write(&caller, br#"{"test":"caller"}"#).unwrap();
    let read = |key: &str| {
        let mut cmd = f.cmd();
        cmd.env("HACK_GLOBAL_CONFIG_PATH", &caller)
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_CLI_HOME", &cli)
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("native"))
            .env("HACK_NATIVE_BINARY", f.path.join("runtime"))
            .args(["config", "get", "--global", key, "--json"]);
        cmd
    };
    assert_eq!(
        json_output(read("test").output().unwrap(), 0)["data"]["value"],
        "candidate"
    );
    assert_eq!(
        json_output(read("runtime.engine").output().unwrap(), 0)["data"]["engine"],
        "native"
    );
    let invalid = |cmd: &mut Command| json_output(cmd.output().unwrap(), 1)["error"].clone();
    let expected = json!({"code":"E_CONFIG_INVALID","message":"Invalid candidate home selection."});
    assert_eq!(
        invalid(read("test").env_remove("HACK_CANDIDATE_NATIVE_HOME")),
        expected
    );
    assert_eq!(
        invalid(read("test").env("HACK_NATIVE_BINARY", "relative")),
        expected
    );
    // For a non-engine key, even a project read activates from the caller's
    // global engine. A project-level Compose preference cannot override it.
    fs::write(f.path.join(".hack/docker-compose.yml"), "services: {}\n").unwrap();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        br#"{"name":"local","runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    let local = || {
        let mut cmd = f.cmd();
        cmd.env("HACK_GLOBAL_CONFIG_PATH", &caller)
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_CLI_HOME", &cli)
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("native"))
            .env("HACK_NATIVE_BINARY", f.path.join("runtime"))
            .env("HACK_NATIVE_HOME", f.path.join("other"))
            .args(["config", "get", "name", "--json"]);
        cmd
    };
    assert_eq!(invalid(&mut local())["code"], "E_CONFIG_INVALID");
    let mismatch = invalid(read("test").env("HACK_NATIVE_HOME", f.path.join("other")));
    assert_eq!(mismatch["code"], "E_CONFIG_INVALID");
    assert!(
        mismatch["message"]
            .as_str()
            .unwrap()
            .contains("receipt-owned")
    );
    fs::write(
        &caller,
        br#"{"test":"caller","runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    assert_eq!(
        json_output(read("test").output().unwrap(), 0)["data"]["value"],
        "caller"
    );
    assert_eq!(
        json_output(local().output().unwrap(), 0)["data"]["value"],
        "local"
    );
}

#[test]
fn an_unset_home_never_probes_the_working_directory_for_native_assets() {
    let f = Fixture::new();
    let home = f.path.join("settings");
    fs::create_dir_all(f.path.join(".hack/assets/native")).unwrap();
    f.script(".hack/assets/native/hack-native", "exit 1");
    let result = json_output(
        f.cmd()
            .env_remove("HOME")
            .env("HACK_HOME", home)
            .args(["config", "get", "--global", "runtime.engine", "--json"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(result["data"]["native_available"], false);
}

#[test]
fn config_plan_preserves_resolution_and_lists_each_missing_binding_by_name() {
    let f = Fixture::new();
    let file = f.path.join(".hack/hack.config.json");
    let source=br#"{"schema_version":1,"name":"example","services":{"web":{"image":"example/web:1","environment":{"PUBLIC":{"env_ref":"TOKEN"}}}}}"#;
    fs::write(&file, source).unwrap();
    let request = |args: &[&str]| {
        f.cmd()
            .args(["config", "plan", "--env", "test"])
            .args(args)
            .output()
            .unwrap()
    };
    let result = json_output(request(&["--json"]), 1);
    assert_eq!(result["ok"], true);
    assert_eq!(result["environment_plan"]["complete"], false);
    assert_eq!(result["local_resolution"]["overlay"], "test");
    let missing = &result["missing_env_references"];
    assert_eq!(missing.as_array().unwrap().len(), 1);
    assert_eq!(missing[0]["kind"], "service");
    assert_eq!(missing[0]["workload"], "web");
    assert_eq!(missing[0]["variable"], "PUBLIC");
    assert_eq!(missing[0]["env_ref"], "TOKEN");
    assert_eq!(missing[0]["pointer"], "/services/web/environment/PUBLIC");
    let text = request(&[]);
    assert_eq!(text.status.code(), Some(1));
    assert!(
        String::from_utf8(text.stdout)
            .unwrap()
            .contains("service web expects TOKEN as PUBLIC, which isn't set")
    );
    assert!(
        String::from_utf8(text.stderr)
            .unwrap()
            .contains("project missing_env_reference")
    );
    assert_eq!(fs::read(&file).unwrap(), source);
    project(&f.path);
    let plan = json_output(request(&["--json"]), 0);
    let validated = json_output(
        validation(&f, &f.path)
            .args(["--env", "test"])
            .output()
            .unwrap(),
        0,
    );
    for k in ["semantic_hash", "local_resolution", "routing_resolution"] {
        assert_eq!(plan[k], validated[k], "{k}");
    }
    assert_eq!(plan["missing_env_references"], json!([]));
    assert_eq!(plan["environment_plan"]["complete"], true);
}

#[test]
fn planning_defers_unrecognized_layers_and_existing_migrations_without_exposing_values() {
    use hack_runtime_core::Hex;
    use sha2::{Digest, Sha256};
    let f = Fixture::new();
    project(&f.path);
    let home = f.path.join("global");
    f.script("hack-cli-compat", "exit 73");
    f.script(
        "hack-config-compiler",
        &format!("printf '%s' '{}'", hack_config_compiler::protocol()),
    );
    let check = || {
        let output = f
            .cmd()
            .env("HACK_HOME", &home)
            .args(["config", "plan", "--json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(73), "{output:?}");
        assert!(output.stdout.is_empty() && output.stderr.is_empty());
    };
    let layer = f.path.join(".hack/hack.env.default.yaml");
    fs::write(&layer, "private-sentinel").unwrap();
    check();
    fs::remove_file(&layer).unwrap();
    let key = Hex(Sha256::digest(f.path.to_str().unwrap().as_bytes()));
    let dir = home.join("env-migrations").join(format!("{key:x}"));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("journal.json"), "{}").unwrap();
    check();
}

#[test]
fn candidate_plan_uses_its_own_domain_and_migration_journal() {
    use hack_runtime_core::Hex;
    use sha2::{Digest, Sha256};

    let f = Fixture::new();
    project(&f.path);
    let caller = f.path.join("caller");
    let cli = f.path.join("candidate");
    let key = Hex(Sha256::digest(f.path.to_str().unwrap().as_bytes()));
    let journal = |home: &Path| {
        home.join("env-migrations")
            .join(format!("{key:x}"))
            .join("journal.json")
    };
    for (dir, domain) in [(&caller, "caller.test"), (&cli, "candidate.test")] {
        fs::create_dir_all(journal(dir).parent().unwrap()).unwrap();
        fs::write(
            dir.join("hack.config.json"),
            json!({"default_domain":domain}).to_string(),
        )
        .unwrap();
    }
    // config plan does not select a runtime engine. A pending launcher
    // activates its native home even when both inputs prefer Compose.
    fs::write(
        caller.join("hack.config.json"),
        br#"{"default_domain":"caller.test","runtime":{"engine":"compose"}}"#,
    )
    .unwrap();
    let project_file = f.path.join(".hack/hack.config.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&project_file).unwrap()).unwrap();
    doc["runtime"] = json!({"engine":"compose"});
    fs::write(project_file, doc.to_string()).unwrap();
    fs::write(journal(&caller), "{}").unwrap();
    let request = || {
        let mut cmd = f.cmd();
        cmd.env("HACK_HOME", &caller)
            .env("HACK_GLOBAL_CONFIG_PATH", caller.join("hack.config.json"))
            .env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_CLI_HOME", &cli)
            .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("native"))
            .env("HACK_NATIVE_BINARY", f.path.join("runtime"))
            .args(["config", "plan", "--json"]);
        cmd
    };
    let plan = json_output(request().output().unwrap(), 0);
    assert_eq!(plan["routing_resolution"]["domain"], "candidate.test");
    let error = json_output(
        request()
            .env("HACK_NATIVE_HOME", f.path.join("other"))
            .output()
            .unwrap(),
        1,
    );
    assert_eq!(error["error"]["code"], "E_CONFIG_INVALID");
    fs::remove_file(journal(&caller)).unwrap();
    fs::write(journal(&cli), "{}").unwrap();
    f.script("hack-cli-compat", "exit 73");
    assert_eq!(request().output().unwrap().status.code(), Some(73));
}

#[test]
fn inactive_scopes_cannot_bypass_the_managed_projection_limit() {
    let f = Fixture::new();
    project(&f.path);
    let mut scopes = serde_json::Map::new();
    let global = (0..240)
        .map(|n| (format!("KEY_{n}"), json!("SYNTHETIC_VALUE")))
        .collect::<serde_json::Map<_, _>>();
    scopes.insert("global".into(), Value::Object(global));
    for i in 0..160 {
        scopes.insert(format!("unused-{i}"), json!({}));
    }
    let layer = json!({"version":1,"secretsprovider":"project_key","values":scopes});
    fs::write(
        f.path.join(".hack/hack.env.default.yaml"),
        layer.to_string(),
    )
    .unwrap();
    f.script("hack-cli-compat", "exit 73");
    let output = f.cmd().args(["config", "plan", "--json"]).output().unwrap();
    assert_eq!(output.status.code(), Some(73));
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
}

#[test]
fn planning_projects_only_the_winning_scope_and_secret_flag_without_decrypting() {
    let f = Fixture::new();
    let dir = f.path.join(".hack");
    // Any attempt to read an actual key would fail.
    fs::create_dir(dir.join(".hack.secret.key")).unwrap();
    fs::write(dir.join("hack.config.json"),br#"{"schema_version":1,"name":"example","services":{"web":{"image":"example/web:1","environment":{"DB":{"env_ref":"TOKEN"}}}}}"#).unwrap();
    fs::write(dir.join("hack.env.default.yaml"),"version: 1\nsecretsprovider: project_key\nvalues:\n  web:\n    TOKEN: SYNTHETIC_BASE\n    REMOVE: SYNTHETIC_DELETE\n").unwrap();
    fs::write(dir.join("hack.env.qa.yaml"),"version: 2\nid: AQEBAQEBAQEBAQEBAQEBAQ\nsecretsprovider: project_key\nvalues:\n  global:\n    TOKEN: {secure: SYNTHETIC_OVERLAY}\n    REMOVE: null\n").unwrap();
    let output = f
        .cmd()
        .args(["config", "plan", "--env", "qa", "--json"])
        .output()
        .unwrap();
    let report = json_output(output, 0);
    assert!(!report.to_string().contains("SYNTHETIC_"));
    assert_eq!(report["environment_plan"]["overlay_exists"], true);
    let web = &report["environment_plan"]["workloads"]["web"];
    assert_eq!(
        web["DB"],
        json!({"kind":"managed","key":"TOKEN","scope":"global","secret":true})
    );
    assert!(web.get("REMOVE").is_none());
}

#[test]
fn project_sharing_requires_a_root_grant_before_contacting_a_runtime() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    let root = f.path.join("checkout");
    let dir = root.join(".hack");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("docker-compose.yml"),
        "name: web_front\nservices: {}\n",
    )
    .unwrap();
    fs::write(dir.join("hack.config.json"), br#"{"name":"fallback"}"#).unwrap();
    f.script("other-runtime", "touch \"$HOME/requested\"; exit 89");
    let request = || {
        let mut cmd = f.cmd();
        cmd.env("HACK_NATIVE_BINARY", f.path.join("other-runtime"))
            .args(["native", "prepare-share", "--json", "--path"])
            .arg(&root);
        cmd
    };
    let error = json_output(request().output().unwrap(), 1);
    assert_eq!(error["error"]["code"], "E_PERMISSION");
    // Compose name wins over the JSON config name. An explicit zero
    // withholds a machine grant without changing the file.
    let config = f.path.join(".config/hack/native/web-front");
    fs::create_dir_all(&config).unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o700)).unwrap();
    let settings = config.join("settings.json");
    let save = |path: &Path| {
        let record = json!({"version": 1, "sharedSource":true, "projectRoots":[path]});
        fs::write(&settings, record.to_string()).unwrap();
        fs::set_permissions(&settings, fs::Permissions::from_mode(0o600)).unwrap();
    };
    save(&root);
    f.script("hack-cli-compat", "exit 73");
    let withheld = json_output(
        request()
            .env("HACK_NATIVE_SHARED_SOURCE", "0")
            .output()
            .unwrap(),
        1,
    );
    assert_eq!(withheld["error"]["code"], "E_PERMISSION");
    // A custom runtime owns the transport once authorized.
    assert_eq!(request().output().unwrap().status.code(), Some(73));
    // An untrusted record has to reach the full settings validator, even
    // when an environment variable would otherwise decide the grant.
    save(&f.path);
    let invalid = || {
        request()
            .env("HACK_NATIVE_SHARED_SOURCE", "0")
            .output()
            .unwrap()
    };
    assert_eq!(invalid().status.code(), Some(73));
    save(&root);
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(invalid().status.code(), Some(73));
    assert!(!f.path.join("requested").exists());
}

#[test]
fn env_overlay_list_describes_names_without_reading_overlay_contents() {
    let f = Fixture::new();
    let dir = f.path.join(".hack");
    project(&f.path);
    fs::write(
        dir.join("hack.local.json"),
        br#"{"schema_version":1,"environment":{"default_overlay":"qa-2"}}"#,
    )
    .unwrap();
    fs::write(
        dir.join("hack.env.production.yaml"),
        "invalid: [SYNTHETIC_VALUE",
    )
    .unwrap();
    fs::write(dir.join("hack.env.production.local.yaml"), "not a config").unwrap();
    fs::write(dir.join("hack.env.dev.local.yaml"), "SYNTHETIC_LOCAL").unwrap();
    for ignored in [
        "none",
        "default",
        "base",
        "with space",
        "a--b",
        "x.y",
        "UPPER",
    ] {
        fs::write(dir.join(format!("hack.env.{ignored}.yaml")), "").unwrap();
    }
    fs::create_dir(dir.join("hack.env.directory.yaml")).unwrap();
    symlink(dir.join("absent"), dir.join("hack.env.link.yaml")).unwrap();
    let list = || {
        let mut cmd = f.cmd();
        cmd.env("PATH", "").args(["env", "overlay", "list"]);
        cmd
    };
    let text = list().output().unwrap();
    assert!(text.status.success(), "{text:?}");
    assert_eq!(
        String::from_utf8(text.stdout).unwrap(),
        concat!(
            "dev\tlocal\t.hack/hack.env.dev.yaml\n",
            "link\tcommitted\t.hack/hack.env.link.yaml\n",
            "production\tcommitted,local\t.hack/hack.env.production.yaml\n",
            "qa-2\tdefault\t.hack/hack.env.qa-2.yaml\n"
        )
    );
    let doc = json_output(list().arg("--json").output().unwrap(), 0);
    assert_eq!(doc["data"]["schema"], "hack.env-overlays.v1");
    assert_eq!(doc["data"]["project"], "example");
    assert!(!doc.to_string().contains("SYNTHETIC"));
    let entries = doc["data"]["overlays"].as_array().unwrap();
    assert_eq!(entries.len(), 4);
    assert_eq!(
        entries[3],
        json!({
            "name": "qa-2",
            "path": dir.join("hack.env.qa-2.yaml"),
            "exists":false,
            "local_path":dir.join("hack.env.qa-2.local.yaml"),
            "local_exists":false,
            "inherited_local_path":null,
            "inherited_local_exists":false,
            "default":true
        })
    );
    fs::write(
        dir.join("hack.local.json"),
        br#"{"schema_version":1,"environment":{"default_overlay":null}}"#,
    )
    .unwrap();
    assert_eq!(
        json_output(list().arg("--json").output().unwrap(), 0)["data"]["overlays"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn compose_env_listing_uses_project_config_and_respects_migration_journals() {
    let f = Fixture::new();
    let dir = f.path.join(".hack");
    fs::write(
        dir.join("docker-compose.yml"),
        "name: different\nservices: {}\n",
    )
    .unwrap();
    fs::write(
        dir.join("hack.config.json"),
        br#"{"name":"Old Project","env":{"default_overlay":"QA_1"},"defaultEnvConfig":"test"}"#,
    )
    .unwrap();
    fs::write(dir.join("hack.env.local.yaml"), "environment: local\n").unwrap();
    let list = || {
        let mut cmd = f.cmd();
        cmd.args(["env", "overlay", "list", "--json", "--no-interactive"]);
        cmd
    };
    let result = json_output(list().output().unwrap(), 0);
    assert_eq!(result["data"]["project"], "old-project");
    assert_eq!(result["data"]["overlays"][0]["name"], "local");
    assert_eq!(result["data"]["overlays"][1]["name"], "qa-1");
    assert_eq!(result["data"]["overlays"][1]["default"], true);
    use sha2::{Digest, Sha256};
    let hash = hack_runtime_core::Hex(Sha256::digest(f.path.to_str().unwrap().as_bytes()));
    let slot = dir.join("env-migrations").join(format!("{hash:x}"));
    fs::create_dir_all(&slot).unwrap();
    fs::write(slot.join("journal.json"), br#"{"state":"applying"}"#).unwrap();
    f.script("hack-cli-compat", r#"printf '%s\n' "$*"; exit 19"#);
    let delegated = list().output().unwrap();
    assert_eq!(delegated.status.code(), Some(19));
    assert_eq!(
        delegated.stdout,
        b"env overlay list --json --no-interactive\n"
    );
}

#[test]
fn names_only_env_preserves_source_order_redaction_and_scope_deletion() {
    let f = Fixture::new();
    project(&f.path);
    let dir = f.path.join(".hack");
    fs::write(
        dir.join("hack.local.json"),
        br#"{"schema_version":1,"environment":{"default_overlay":"qa"}}"#,
    )
    .unwrap();
    let base = dir.join("hack.env.default.yaml");
    let overlay = dir.join("hack.env.qa.yaml");
    fs::write(&base,"version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    Z: SYNTHETIC_VALUE\n    A: 12\n    REMOVED: true\n  web:\n    Z: service\n  retired:\n    OLD: false\n").unwrap();
    fs::write(&overlay,"version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    Z: overlay\n    REMOVED: null\n  web:\n    TOKEN: {secure: SYNTHETIC_ENCRYPTED}\n    A: null\n").unwrap();
    let list = || {
        let mut cmd = f.cmd();
        cmd.env("PATH", "")
            .args(["env", "list", "--service", "web"]);
        cmd
    };
    let out = json_output(list().arg("--json").output().unwrap(), 0);
    assert!(!out.to_string().contains("SYNTHETIC"));
    assert_eq!(out["project"], "example");
    assert_eq!(out["files"], json!([base, overlay]));
    assert_eq!(out["key_state"], "missing");
    assert_eq!(out["env_selection"]["effective"], "qa");
    assert_eq!(out["scopes"], json!(["global", "retired", "web"]));
    assert_eq!(out["unknown_scopes"], json!(["retired"]));
    let vars = out["vars"].as_array().unwrap();
    assert_eq!(vars.len(), 2);
    assert_eq!(vars[0]["key"], "Z");
    assert_eq!(vars[0]["scope"], "global");
    assert_eq!(vars[0]["layer"], overlay.to_str().unwrap());
    assert_eq!(vars[1]["key"], "TOKEN");
    assert_eq!(vars[1]["services"], json!(["web"]));
    assert_eq!(vars[1]["storage"]["kind"], "secret");
    assert!(vars.iter().all(|v| v.get("value").is_none()));
    let text = list().output().unwrap();
    assert!(text.status.success() && text.stderr.is_empty());
    assert!(String::from_utf8(text.stdout).unwrap().ends_with(&format!(
        "Z\tglobal\tset\t{0}\nTOKEN\tweb\tset\t{0}\n",
        overlay.display()
    )));
    let plain = json_output(
        list().args(["--json", "--env", "base"]).output().unwrap(),
        0,
    );
    assert_eq!(plain["env_selection"]["default"], "qa");
    assert!(plain["env_selection"]["effective"].is_null());
    assert_eq!(plain["files"], json!([base]));
    assert_eq!(plain["vars"][0]["scope"], "web");
    assert_eq!(plain["vars"][1]["key"], "A");
    assert_eq!(plain["vars"][2]["key"], "REMOVED");

    let revealed = json_output(
        list()
            .args(["--json", "--plaintext-values"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(revealed["vars"][0]["value"], "overlay");
    assert!(revealed["vars"][1].get("value").is_none());
    assert!(!revealed.to_string().contains("SYNTHETIC"));
    f.script("hack-cli-compat", "printf 'owner\\n'; exit 16");
    for flag in ["--show-values", "--show-secrets"] {
        let output = list().args(["--json", flag]).output().unwrap();
        let denied = json_output(output, 1);
        assert_eq!(denied["error"]["code"], "E_USAGE");
        assert!(!denied.to_string().contains("SYNTHETIC"));
    }
}

#[test]
fn env_get_writes_the_selected_plain_value_only_and_never_falls_back_after_deletion() {
    let f = Fixture::new();
    let dir = f.path.join(".hack");
    fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  api: {image: scratch}\n",
    )
    .unwrap();
    fs::write(
        dir.join("hack.env.default.yaml"),
        r#"version: 1
secretsprovider: project_key
values:
  global:
    MESSAGE: global
    DROP: base
    OTHER: {secure: SYNTHETIC_ENCRYPTED}
    EMPTY: ""
  api:
    MESSAGE: " line 1\nline 2 "
    SAME: false
  host:
    MESSAGE: host
"#,
    )
    .unwrap();
    fs::write(
        dir.join("hack.env.qa.yaml"),
        "version: 1\nsecretsprovider: project_key\nvalues:\n  api:\n    DROP: null\n",
    )
    .unwrap();
    f.script("hack-cli-compat", "exit 42");
    let get = |key: &str| {
        f.cmd()
            .env("DROP", "ambient")
            .env("PATH", "")
            .args(["env", "get", key, "--service", "api", "--env", "qa"])
            .output()
            .unwrap()
    };
    for (key, expected) in [
        ("MESSAGE", " line 1\nline 2 "),
        ("SAME", "false"),
        ("EMPTY", ""),
    ] {
        let out = get(key);
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        assert_eq!(out.stdout, expected.as_bytes());
    }
    for key in ["DROP", "MISSING"] {
        let out = get(key);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(
            out.stderr,
            b"Env value is not set in the selected scope and overlay.\n"
        );
    }
    for key in ["OTHER", "api.MESSAGE", "MESSAGE=value"] {
        let out = get(key);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(out.stderr,b"Unable to read env value. Check the key, arguments, project env configuration, and key/backend access. Use hack env get --help for usage.\n")
    }
}

#[test]
fn explain_has_distinct_host_and_service_precedence_and_no_value_field() {
    let f = Fixture::new();
    let dir = f.path.join(".hack");
    fs::write(
        dir.join("docker-compose.yml"),
        "services:\n  web:\n    image: example/web:1\n",
    )
    .unwrap();
    let base = dir.join("hack.env.default.yaml");
    fs::write(&base,"version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    TOKEN: SYNTHETIC_GLOBAL\n  web:\n    TOKEN: SYNTHETIC_SERVICE\n  host:\n    TOKEN: SYNTHETIC_HOST\n").unwrap();
    let explain = |key: &str| {
        let mut cmd = f.cmd();
        cmd.env("PATH", "").args(["env", "explain", key]);
        cmd
    };
    let host = json_output(explain("web.TOKEN").arg("--json").output().unwrap(), 0);
    assert_eq!(host["available"], true);
    assert_eq!(host["effective_scope"], "host");
    assert_eq!(host["delivered_to"], json!(["host", "lifecycle"]));
    assert_eq!(host["source"], format!("host:{}", base.display()));
    assert!(!host.to_string().contains("SYNTHETIC"));
    let service = json_output(
        explain("TOKEN")
            .args(["--json", "--service", "web", "--target", "compose"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(service["effective_scope"], "web");
    assert_eq!(service["delivered_to"], json!(["compose"]));
    assert_eq!(service["source"], format!("web:{}", base.display()));
    let unknown = json_output(explain("removed.TOKEN").arg("--json").output().unwrap(), 0);
    assert_eq!(unknown["available"], false);
    assert!(unknown["source"].is_null());
    assert_eq!(unknown["delivered_to"], json!([]));
    let missing = explain("MISSING").output().unwrap();
    assert!(missing.status.success() && missing.stderr.is_empty());
    assert!(
        String::from_utf8(missing.stdout)
            .unwrap()
            .contains("available\tno\nsecret\tno\nkind\tnone\n")
    );
}

#[test]
fn log_pipe_checks_candidate_ownership_before_options_or_input() {
    let f = Fixture::new();
    let mut pipe = f.cmd();
    pipe.env("HACK_CANDIDATE_DEFAULT", "native")
        .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
        .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
        .env("HACK_CANDIDATE_CLI_HOME", f.path.join("cli"))
        .args(["log-pipe", "--format", "invalid"]);
    let out = pipe.output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(
        out.stderr,
        b"ERROR: E_CONFIG_INVALID: Invalid candidate home selection.\n"
    );
    let out = pipe
        .env("HACK_CANDIDATE_NATIVE_HOME", f.path.join("native"))
        .env("HACK_NATIVE_HOME", f.path.join("other"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(out.stderr.starts_with(
        b"ERROR: E_CONFIG_INVALID: hack-next requires its receipt-owned native home."
    ));
    assert!(!f.path.join("native").exists() && !f.path.join("cli").exists());
}

#[test]
fn log_readers_honor_override_precedence_before_opening_paths() {
    let f = Fixture::new();
    let launch = || {
        let mut cmd = f.cmd();
        cmd.env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-v5")
            .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
            .env("HACK_HOME", "relative-cli");
        cmd
    };
    for (override_path, name) in [
        (" relative-native ", "HACK_NATIVE_HOME"),
        ("  ", "HACK_HOME"),
    ] {
        let mut cmd = launch();
        cmd.env("HACK_NATIVE_HOME", override_path);
        let out = cmd.args(["log-pipe", "--format", "bad"]).output().unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        assert_eq!(
            out.stderr,
            format!("ERROR: {name} must be an absolute path.\n").as_bytes()
        );
    }
    let native = f.path.join("absolute-native");
    let client = || {
        let mut cmd = launch();
        cmd.env("HACK_NATIVE_HOME", &native);
        cmd
    };
    // Choosing the native runtime does not make a relative CLI log path safe.
    let out = client().arg("log-pipe").output().unwrap();
    assert!(out.status.success() && out.stdout.is_empty() && out.stderr.is_empty());
    let out = client().args(["daemon", "logs"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert_eq!(out.stderr, b"ERROR: HACK_HOME must be an absolute path.\n");
    let out = client().args(["activity", "--json"]).output().unwrap();
    assert_eq!(json_output(out, 1)["error"]["code"], "E_PATH_CONFLICT");
    let out = launch().args(["activity", "--json"]).output().unwrap();
    assert_eq!(json_output(out, 1)["error"]["code"], "E_UNEXPECTED");
    for mut cmd in [client(), launch()] {
        let out = cmd
            .env("HACK_CANDIDATE_CLI_HOME", f.path.join(".hack"))
            .env("HACK_CANDIDATE_NATIVE_HOME", &native)
            .arg("log-pipe")
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty());
    }
    let out = launch()
        .env("HACK_RUNTIME_BACKEND", "compose")
        .env("HACK_NATIVE_HOME", "relative-native")
        .arg("log-pipe")
        .output()
        .unwrap();
    assert!(out.status.success() && out.stderr.is_empty());
    assert!(!native.exists() && !f.path.join("relative-cli").exists());
}

#[test]
fn log_pipe_rejects_invalid_options_before_consuming_input() {
    use std::io::Seek;

    let f = Fixture::new();
    let source = f.path.join("input");
    fs::write(&source, "untouched\n").unwrap();
    let mut input = fs::File::open(source).unwrap();
    for (format, stream, message) in [
        (" other ", "unknown", "Invalid --format: other"),
        (" plain ", " \u{feff}stderr2 ", "Invalid --stream: stderr2"),
        ("auto", "out\u{1b}[2J", "Invalid --stream: out\\u{1b}[2J"),
    ] {
        let out = f
            .cmd()
            .env("PATH", "")
            .args(["log-pipe", "--stream", stream, "--format", format])
            .stdin(input.try_clone().unwrap())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert_eq!(input.stream_position().unwrap(), 0);
        assert!(out.stdout.is_empty());
        assert_eq!(
            out.stderr,
            format!("ERROR: {message}\nSee `hack log-pipe --help` for usage.\n").as_bytes()
        );
    }
}

#[test]
fn log_pipe_preserves_line_boundaries_and_stdout_stderr_ownership() {
    use std::{io::Write, process::Stdio};
    let f = Fixture::new();
    let run =
        |stream: &str, format: &str| {
            let mut child = f
                .cmd()
                .env("PATH", "")
                .args(["log-pipe", "--format", format, "--stream", stream])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(
            b"\xef\xbb\xbfapi | level=debug msg=\"up now\"\r\n\r\nworker | bad \xff\r\nlast"
        ).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{out:?}");
            let (bytes, other) = if stream == "stdout" {
                (out.stdout, out.stderr)
            } else {
                (out.stderr, out.stdout)
            };
            assert!(other.is_empty());
            String::from_utf8(bytes).unwrap()
        };
    assert_eq!(
        run("stdout", "auto"),
        "[DEBUG] [api] up now\n\n[worker] bad \u{fffd}\nlast\n"
    );
    assert_eq!(
        run("stderr", "docker-compose"),
        "[ERROR] [api] up now\n[ERROR] \n[ERROR] [worker] bad \u{fffd}\n[ERROR] last\n"
    );
    assert_eq!(
        run("stdout", "plain"),
        "[DEBUG] up now\n\nworker | bad \u{fffd}\nlast\n"
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn detached_up_reports_setup_once_without_launching_a_helper_or_creating_a_runtime() {
    let f = Fixture::new();
    let root = f.path.join("checkout");
    project(&root);
    f.script("hack-native", "touch invoked;exit 88");
    f.script("hack-cli-compat", "echo full >> handoffs;exit 74");
    let home = f.path.join("managed");
    let native = f.path.join("runtime");
    let run = || {
        let mut cmd = f.cmd();
        cmd.env("HACK_CANDIDATE_DEFAULT", "native")
            .env("HACK_CANDIDATE_ENTRYPOINT", "hack-next")
            .env("HACK_CANDIDATE_CLI_HOME", &home)
            .env("HACK_CANDIDATE_NATIVE_HOME", &native)
            .env("HACK_NATIVE_BINARY", f.path.join("hack-native"))
            .args(["up", "--path"])
            .arg(&root);
        cmd
    };
    fs::create_dir(&home).unwrap();
    let result = json_output(
        run()
            .args(["--json", "--profile", "private"])
            .output()
            .unwrap(),
        1,
    );
    let command = format!("{}/.hack-next/bin/hack-next native setup", f.path.display());
    assert_eq!(
        result,
        json!({"ok":false,"error":{"code":"E_NATIVE_SETUP_REQUIRED",
        "message":format!("Native runtime is not set up; run {command}."),
        "detail":{"runtime_setup":"not_set_up","native_code":"E_NATIVE_SETUP_REQUIRED"}}})
    );
    let file = home.join("activity.jsonl");
    let log = fs::read_to_string(&file).unwrap();
    let record: Value = serde_json::from_str(&log).unwrap();
    assert_eq!(record["action"], "up");
    assert_eq!(record["backend"], "native");
    assert_eq!(record["outcome"], "failed");
    assert_eq!(record["error_code"], "E_NATIVE_SETUP_REQUIRED");
    assert_eq!(record["phase"], Value::Null);
    assert!(!log.contains("private"));
    assert!(!f.path.join("handoffs").exists());
    let targeted = json_output(run().args(["--json", "web"]).output().unwrap(), 1);
    assert_eq!(
        targeted, result,
        "setup must precede the selected-service refusal"
    );
    let blocked = run().args(["-d", "--no-interactive"]).output().unwrap();
    assert_eq!(blocked.status.code(), Some(1));
    assert!(
        String::from_utf8(blocked.stdout)
            .unwrap()
            .starts_with("Native engine (preview)")
    );
    let guidance = format!(
        "! native runtime  setup required\n  this start needs the native runtime. run:\n  {command} --accept-downloads\n"
    );
    assert_eq!(String::from_utf8(blocked.stderr).unwrap(), guidance);
    let plain = run()
        .env("HACK_LOGGER", "plain")
        .args(["-d", "--no-interactive"])
        .output()
        .unwrap();
    assert_eq!(plain.status.code(), Some(1));
    assert!(plain.stdout.is_empty());
    let text = String::from_utf8(plain.stderr).unwrap();
    assert!(text.starts_with("INFO: Native engine (preview)"));
    assert!(text.ends_with(&guidance));
    let log = fs::read_to_string(&file).unwrap();
    assert_eq!(log.lines().count(), 4);
    assert!(!f.path.join("handoffs").exists());
    use std::os::unix::fs::MetadataExt;
    let trace = f.path.join("trace.jsonl");
    let traced = run()
        .args(["--json", "--timings", "--timings-file", "trace.jsonl"])
        .output()
        .unwrap();
    assert_eq!(json_output(traced, 1), result);
    let read_trace = |file: &Path| {
        let data = fs::read_to_string(file).unwrap();
        assert!(data.ends_with('\n'));
        assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
        let records = data
            .lines()
            .map(|s| hack_runtime_core::timings::Record::parse_line(s).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].step, "cli.autostart");
        assert_eq!(records[1].step, "runtime.request");
        assert_eq!(records[2].step, "command.total");
        assert_eq!(
            records[2].outcome,
            hack_runtime_core::timings::Outcome::Error
        );
        for child in &records[..2] {
            assert_eq!(child.trace, records[2].trace);
            assert_eq!(child.parent.as_ref(), Some(&records[2].span));
        }
        data
    };
    let original = read_trace(&trace);
    let timeline = run()
        .args([
            "-d",
            "--no-interactive",
            "--timings",
            "--timings-file",
            "second.jsonl",
        ])
        .output()
        .unwrap();
    assert_eq!(timeline.status.code(), Some(1));
    let lines = String::from_utf8(timeline.stderr).unwrap();
    assert!(lines.starts_with("Startup timeline ("));
    assert!(
        lines.contains(
            "  All containers started: not observed\n  All services ready: not observed\n"
        )
    );
    assert!(lines.contains("  cli.autostart  ") && lines.contains("  runtime.request  "));
    assert!(lines.ends_with(&guidance));
    read_trace(&f.path.join("second.jsonl"));
    for relative in ["trace.jsonl", "redirect"] {
        if relative == "redirect" {
            symlink(&trace, f.path.join(relative)).unwrap();
        }
        let duplicate = run()
            .args([
                "-d",
                "--no-interactive",
                "--timings",
                "--timings-file",
                relative,
            ])
            .output()
            .unwrap();
        assert_eq!(duplicate.status.code(), Some(1));
        assert_eq!(
            String::from_utf8(duplicate.stderr).unwrap(),
            format!("Could not create the timings file.\n{guidance}")
        );
        assert_eq!(fs::read_to_string(&trace).unwrap(), original);
    }
    let log = fs::read_to_string(&file).unwrap();
    assert_eq!(log.lines().count(), 8);
    for flags in [
        &[
            "--json",
            "--timings-file",
            "forwarded.jsonl",
            "--target",
            "local",
        ][..],
        &["--json", "--refresh-images", "--offline"],
    ] {
        assert_eq!(run().args(flags).status().unwrap().code(), Some(74));
    }
    assert!(!f.path.join("forwarded.jsonl").exists());
    assert_eq!(
        run()
            .env("HACK_AUTOSTART_LOGIN", "1")
            .arg("--json")
            .status()
            .unwrap()
            .code(),
        Some(74)
    );
    assert_eq!(
        run()
            .env("HACK_VM_AGENT_BINARY", "custom")
            .arg("--json")
            .status()
            .unwrap()
            .code(),
        Some(74)
    );
    fs::write(
        home.join("hack.config.json"),
        br#"{"containers":{"host_ca_bundle":"auto"}}"#,
    )
    .unwrap();
    assert_eq!(run().arg("--json").status().unwrap().code(), Some(74));
    assert_eq!(fs::read_to_string(file).unwrap(), log);
    assert_eq!(
        fs::read_to_string(f.path.join("handoffs")).unwrap(),
        "full\n".repeat(5)
    );
    assert!(!native.exists());
    assert!(!f.path.join("invoked").exists());
    assert!(!root.join(".hack/.internal").exists());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn empty_down_retires_only_private_stderr_with_a_valid_scope_and_budget() {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let f = Fixture::new();
    let root = f.path.join("checkout");
    project(&root);
    let home = f.path.join("native");
    f.script("hack-native", "touch invoked;exit 88");
    f.script("hack-cli-compat", "echo handoff >> handoffs;exit 74");
    let command = || {
        let mut cmd = f.cmd();
        cmd.env("HACK_RUNTIME_BACKEND", "native")
            .env("HACK_NATIVE_HOME", &home)
            .args(["down", "--json", "--path"])
            .arg(&root);
        cmd
    };
    let private = |p: &Path| {
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(p)
            .unwrap()
    };
    let attempt = "failed-start-0188525d-f22c-7988-b321-5ea1b387602a";
    let authored = root.join(".hack/.internal/native-authored-runs");
    let legacy = root.join(".hack/.internal/native-runs");
    for store in [&authored, &legacy] {
        private(&store.join(attempt));
        for (file, bytes) in [
            (store.join(".gitignore"), "*\n"),
            (store.join(attempt).join("owner.stderr"), "retained"),
        ] {
            fs::write(&file, bytes).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    assert!(command().output().unwrap().status.success());
    assert!(!home.exists() && authored.join(attempt).is_dir() && legacy.join(attempt).is_dir());
    private(&home);
    let invalid = command()
        .env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "999")
        .output()
        .unwrap();
    assert_eq!(json_output(invalid, 1)["error"]["code"], "E_USAGE");
    assert!(authored.join(attempt).is_dir() && legacy.join(attempt).is_dir());
    let extra = legacy.join(attempt).join("unrelated");
    fs::write(&extra, b"keep").unwrap();
    assert_eq!(command().status().unwrap().code(), Some(74));
    assert!(extra.exists() && authored.join(attempt).is_dir());
    fs::remove_file(extra).unwrap();
    let done = command()
        .args(["--recover", "--branch", "test"])
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
    let data: Value = serde_json::from_slice(&done.stdout).unwrap();
    assert_eq!(data["data"]["outcome"], "nothing_retained");
    for store in [&authored, &legacy] {
        assert!(!store.join(attempt).exists());
        assert_eq!(fs::read(store.join(".gitignore")).unwrap(), b"*\n");
    }
    assert_eq!(
        fs::read_to_string(f.path.join("handoffs")).unwrap(),
        "handoff\n"
    );
    assert!(!f.path.join("invoked").exists());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn native_status_and_stop_keep_timings_separate_from_the_answer() {
    use hack_runtime_core::timings::{Outcome, Record};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let f = Fixture::new();
    let root = f.path.join("checkout");
    project(&root);
    let home = f.path.join("native");
    f.script("hack-native", "touch invoked; exit 88");
    f.script("hack-cli-compat", "echo full >> handoffs; exit 74");
    let command = |op: &str| {
        let mut cmd = f.cmd();
        cmd.env("HACK_RUNTIME_BACKEND", "native")
            .env("HACK_NATIVE_HOME", &home)
            .args([op, "--path"])
            .arg(&root);
        cmd
    };
    let check = |file: &str, outcome: Outcome| {
        let path = f.path.join(file);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.ends_with('\n'));
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        let root = Record::parse_line(text.trim_end()).unwrap();
        assert_eq!(root.step, "command.total");
        assert!(root.parent.is_none() && root.attrs.is_empty());
        assert_eq!(root.outcome, outcome);
        text
    };
    for (status, file) in [("runtime_not_set_up", "before"), ("not_started", "empty")] {
        if status == "not_started" {
            fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        }
        let plain = command("ps").args(["--json", "--wide"]).output().unwrap();
        let timed = command("ps")
            .args(["--json", "--wide", "--timings", "--timings-file", file])
            .output()
            .unwrap();
        assert!(timed.status.success(), "{timed:?}");
        assert_eq!(plain.stdout, timed.stdout);
        assert_eq!(json_output(plain, 0)["data"]["status"], status);
        let diagnostic = String::from_utf8(timed.stderr).unwrap();
        assert!(diagnostic.starts_with("Status timeline (") && diagnostic.ends_with(" ms)\n"));
        assert_eq!(diagnostic.lines().count(), 1);
        check(file, Outcome::Ok);
        assert_eq!(home.exists(), status == "not_started");
    }
    let down = command("down")
        .args([
            "--json",
            "--recover",
            "--timings",
            "--timings-file",
            "down.trace",
        ])
        .output()
        .unwrap();
    assert!(down.status.success(), "{down:?}");
    let result: Value = serde_json::from_slice(&down.stdout).unwrap();
    assert_eq!(result["data"]["outcome"], "nothing_retained");
    assert!(result["data"].get("timings").is_none());
    let diagnostic = String::from_utf8(down.stderr).unwrap();
    let lines: Vec<_> = diagnostic.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("INFO: Nothing to recover:"));
    assert!(lines[1].starts_with("Stop timeline ("));
    let original = check("down.trace", Outcome::Ok);
    let collision = command("down")
        .args(["--json", "--timings", "--timings-file", "down.trace"])
        .output()
        .unwrap();
    assert!(collision.status.success());
    assert_eq!(
        String::from_utf8(collision.stderr).unwrap(),
        format!("Could not create the timings file.\n{}\n", lines[0])
    );
    assert_eq!(check("down.trace", Outcome::Ok), original);
    let usage = command("down")
        .env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "999")
        .args(["--timings", "--timings-file", "invalid"])
        .output()
        .unwrap();
    assert_eq!(usage.status.code(), Some(1));
    let error = String::from_utf8(usage.stderr).unwrap();
    assert!(
        error.starts_with("Stop timeline (") && error.contains("\nERROR: Compose startup timeout")
    );
    check("invalid", Outcome::Error);
    // A timing diagnostic cannot turn a usage refusal into a successful
    // broken-pipe exit or keep its machine result off stdout.
    for flags in [&["--timings"][..], &["--timings-file", "down.trace"]] {
        let (read, write) = std::io::pipe().unwrap();
        drop(read);
        let closed = command("down")
            .env("HACK_COMPOSE_STARTUP_TIMEOUT_MS", "999")
            .arg("--json")
            .args(flags)
            .stderr(write)
            .output()
            .unwrap();
        assert_eq!(json_output(closed, 1)["error"]["code"], "E_USAGE");
    }
    assert!(!root.join(".hack/.internal").exists());
    assert_eq!(fs::read_dir(&home).unwrap().count(), 0);
    assert!(!f.path.join("handoffs").exists());

    let runs = root.join(".hack/.internal/native-authored-runs");
    fs::create_dir_all(&runs).unwrap();
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&runs, fs::Permissions::from_mode(0o700)).unwrap();
    let marker = runs.join(".gitignore");
    fs::write(&marker, "*\n").unwrap();
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
    let key = hack_runtime_core::Hex(Sha256::digest(b"null"));
    let retained = runs.join(format!("{key:x}.start.json"));
    fs::write(&retained, b"retained").unwrap();
    for op in ["ps", "down"] {
        let deferred = command(op)
            .args(["--timings", "--timings-file", "later"])
            .output()
            .unwrap();
        assert_eq!(deferred.status.code(), Some(74), "{deferred:?}");
        assert!(deferred.stdout.is_empty() && deferred.stderr.is_empty());
        assert!(!f.path.join("later").exists());
    }
    assert_eq!(
        fs::read_to_string(f.path.join("handoffs")).unwrap(),
        "full\nfull\n"
    );
    assert_eq!(fs::read(retained).unwrap(), b"retained");
    assert!(!f.path.join("invoked").exists());
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "commands/intent.rs"]
mod intent;

#[test]
fn open_validates_an_explicit_branch_before_reporting_no_routes() {
    let f = Fixture::new();
    fs::write(
        f.path.join(".hack/hack.config.json"),
        r#"{"schema_version":1,"name":"example","services":{"web":{"image":"example/web:1"}}}"#,
    )
    .unwrap();
    let invoke = |branch: &str| {
        json_output(
            f.cmd()
                .args(["open", "--json", "--branch", branch])
                .env("HACK_RUNTIME_BACKEND", "native")
                .output()
                .unwrap(),
            1,
        )
    };
    assert_eq!(invoke("feature/test")["error"]["code"], "E_CONFIG_INVALID");
    assert_eq!(
        invoke("feature-test")["error"]["code"],
        "E_NATIVE_PROJECT_UNSUPPORTED"
    );
}

#[test]
fn invalid_selectors_are_rejected_before_dispatch_without_echo_or_replay() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "echo invoked > called; exit 73");
    for args in [
        &["config", "validate", "--env", "KEY=untouched"][..],
        &["env", "set", "--env", "KEY=untouched"],
        &["up", "--env", "KEY=untouched", "--json"],
        &["commands", "read", "--project", "KEY=untouched", "--json"],
        &["exec", "--env", "KEY=untouched", "--project", "!"],
    ] {
        let result = f.cmd().args(args).output().unwrap();
        assert_eq!(result.status.code(), Some(1), "{args:?}");
        let out = String::from_utf8(result.stdout).unwrap();
        let err = String::from_utf8(result.stderr).unwrap();
        assert!(!out.contains("untouched") && !err.contains("untouched"));
        if args.contains(&"--json") {
            assert!(err.is_empty());
            assert_eq!(
                serde_json::from_str::<Value>(&out).unwrap()["error"]["code"],
                "E_USAGE"
            );
        } else {
            assert!(out.contains("Usage:"), "{args:?}");
            assert!(err.starts_with("ERROR: Invalid --env value."));
        }
        assert!(!f.path.join("called").exists());
    }
}

#[test]
fn sensitive_selection_errors_never_mix_help_with_a_plaintext_stream() {
    let f = Fixture::new();
    f.script("hack-cli-compat", "exit 73");
    for args in [
        &["env", "get"][..],
        &["env", "get", "KEY", "--env", "F=masked"],
        &["env", "get", "--project", "F=masked"],
    ] {
        let result = f.cmd().args(args).output().unwrap();
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(stderr.starts_with("Unable to read env value."));
        assert!(!stderr.contains("masked"));
    }
}
